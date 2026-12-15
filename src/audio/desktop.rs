//! Prefer process exclusion for the whole PC. A process loopback spans every
//! output, so it must never replace a user's explicit device list.
use super::chime::ChimeFilter;
use super::*;
use crate::config::AudioCaptureMode;

#[derive(Default)]
pub(super) struct Desktop {
    filtered: Option<Endpoint>,
    devices: HashMap<String, Endpoint>,
    failed: HashSet<String>,
    chime: ChimeFilter,
}

fn can_exclude(settings: &Settings) -> bool {
    settings.desktop_audio
        && match settings.audio_mode() {
            AudioCaptureMode::AllPc => true,
            AudioCaptureMode::SelectedDevices => settings.output_devices.is_none(),
            AudioCaptureMode::GameOnly | AudioCaptureMode::SelectedApps => false,
        }
}

impl Desktop {
    pub(super) fn new(settings: &Settings) -> Self {
        let mut desktop = Self::default();
        if can_exclude(settings) && crate::platform::application_audio_supported() {
            desktop.filtered = Endpoint::excluding_gavnel().ok();
        }
        desktop
    }

    pub(super) fn refresh(&mut self, settings: &Settings, warnings: &Sender<String>) {
        if self.filtered.is_some() || !settings.desktop_audio || settings.application_audio() {
            return;
        }
        let mut devices = match enumerate_devices(false) {
            Ok(devices) => devices,
            Err(error) => {
                if self.failed.insert("enumeration".into()) {
                    let _ = warnings.try_send(format!(
                        "Could not find PC audio devices; retrying: {error:#}"
                    ));
                }
                return;
            }
        };
        if let Some(ids) = &settings.output_devices
            && settings.audio_mode() == AudioCaptureMode::SelectedDevices
        {
            devices.retain(|device| ids.contains(&device.id));
        }
        let errors = refresh_outputs(&mut self.devices, &devices, |id| Endpoint::open(false, id));
        let previous = std::mem::take(&mut self.failed);
        for (id, error) in errors {
            if !previous.contains(&id) {
                let _ = warnings.try_send(error);
            }
            self.failed.insert(id);
        }
        if devices.is_empty() {
            if !previous.contains("no-output") {
                let _ = warnings.try_send("No PC playback device is available; reconnect a speaker or headset. Retrying automatically.".into());
            }
            self.failed.insert("no-output".into());
        }
    }

    pub(super) fn read(&mut self, clock: &Clock, warnings: &Sender<String>) {
        if let Some(endpoint) = &mut self.filtered {
            if let Err(error) = endpoint.read(clock) {
                self.filtered = None;
                let _ =
                    warnings.try_send(format!("PC audio device changed; reconnecting: {error}"));
            }
            return;
        }
        self.devices
            .retain(|_, endpoint| match endpoint.read(clock) {
                Ok(()) => true,
                Err(error) => {
                    let _ = warnings
                        .try_send(format!("PC audio device changed; reconnecting: {error}"));
                    false
                }
            });
    }

    pub(super) fn mix(&mut self, position: u64, mix: &mut [[f32; 2]], gain: f32, clock: &Clock) {
        if let Some(endpoint) = &mut self.filtered {
            endpoint.mix(position as i64, mix, gain, None);
            return;
        }
        if self.devices.is_empty() {
            return;
        }
        for endpoint in self.devices.values_mut() {
            endpoint.mix(position as i64, mix, gain, None);
        }
        self.chime
            .process(mix, clock.origin + position * TICKS / 48_000);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "plays a quiet notification and checks Windows process loopback in memory"]
    fn all_pc_excludes_audible_notification() {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).unwrap() };
        let clock = Clock::new().unwrap();
        let mut local = Endpoint::open_process(std::process::id()).unwrap();
        let mut desktop = Desktop::new(&Settings::default());
        assert!(desktop.filtered.is_some());
        let (warnings, errors) = crossbeam_channel::unbounded();
        let sound = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(100));
            let wave = crate::feedback::chime(0.1);
            unsafe {
                assert!(
                    PlaySoundW(
                        PCWSTR(wave.as_ptr().cast()),
                        None,
                        SND_MEMORY | SND_NODEFAULT
                    )
                    .as_bool()
                );
            }
        });
        while clock.now() < TICKS * 8 / 10 {
            local.read(&clock).unwrap();
            desktop.read(&clock, &warnings);
            std::thread::sleep(Duration::from_millis(5));
        }
        sound.join().unwrap();
        assert!(errors.is_empty());
        let mut audible = vec![[0.0; 2]; 38_400];
        let mut captured = audible.clone();
        local.mix(0, &mut audible, 1.0, None);
        desktop.mix(0, &mut captured, 1.0, &clock);
        drop((local, desktop));
        unsafe { CoUninitialize() };
        for (_, hz, _) in chime::NOTES {
            let amplitude = |frames: &[[f32; 2]]| {
                let (mut re, mut im) = (0.0, 0.0);
                for (i, sample) in frames.iter().enumerate() {
                    let phase = std::f32::consts::TAU * hz * i as f32 / 48_000.0;
                    re += sample[0] * phase.cos();
                    im += sample[0] * phase.sin();
                }
                re.hypot(im)
            };
            let (heard, recorded) = (amplitude(&audible), amplitude(&captured));
            assert!(heard > 0.01, "No local chime at {hz} Hz");
            assert!(
                recorded < heard / 10.0,
                "{hz} Hz local {heard}, recorded {recorded}"
            );
        }
    }

    #[test]
    fn exclusion_never_broadens_selected_sources() {
        let mut settings = Settings {
            desktop_audio: true,
            ..Default::default()
        };
        assert!(can_exclude(&settings));
        settings.output_devices = Some(vec!["headset".into()]);
        assert!(!can_exclude(&settings));
        settings.output_devices = Some(vec![]);
        assert!(!can_exclude(&settings));
        for mode in [AudioCaptureMode::GameOnly, AudioCaptureMode::SelectedApps] {
            settings.audio_capture_mode = Some(mode);
            assert!(!can_exclude(&settings));
        }
        settings.audio_capture_mode = Some(AudioCaptureMode::AllPc);
        assert!(can_exclude(&settings));
        settings.desktop_audio = false;
        assert!(!can_exclude(&settings));
    }
}
