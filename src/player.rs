mod layout;
pub(crate) mod overlay;
mod source;
use anyhow::Result;
use eframe::egui;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
};
use windows::{
    Win32::{
        Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
        Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH},
        Media::MediaFoundation::*,
        System::Com::{
            StructuredStorage::{PropVariantClear, PropVariantToGUID},
            *,
        },
        UI::WindowsAndMessaging::*,
    },
    core::{BSTR, Interface, implement, w},
};

#[implement(IMFMediaEngineNotify)]
struct Events {
    ctx: egui::Context,
    visible: Arc<AtomicBool>,
    error: Arc<AtomicU32>,
    first_frame: Arc<AtomicBool>,
}
impl IMFMediaEngineNotify_Impl for Events_Impl {
    fn EventNotify(&self, event: u32, _param1: usize, param2: u32) -> windows::core::Result<()> {
        if event == MF_MEDIA_ENGINE_EVENT_ERROR.0 as u32 {
            self.error.store(param2.max(1), Ordering::Relaxed);
        }
        if event == MF_MEDIA_ENGINE_EVENT_FIRSTFRAMEREADY.0 as u32 {
            self.first_frame.store(true, Ordering::Release);
        }
        if self.visible.load(Ordering::Relaxed) {
            self.ctx.request_repaint();
        }
        Ok(())
    }
}
struct Foundation;
impl Drop for Foundation {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
        }
    }
}
// The window procedure borrows this stable address until DestroyWindow returns.
struct VideoWindow(HWND, Box<AtomicBool>);
impl Drop for VideoWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

impl VideoWindow {
    fn create(parent: HWND) -> Result<Self> {
        unsafe {
            let instance = HINSTANCE(GetWindowLongPtrW(parent, GWLP_HINSTANCE) as _);
            let class = w!("Gavnel.VideoSurface");
            let _ = RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(video_window_proc),
                hInstance: instance,
                lpszClassName: class,
                hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
                ..Default::default()
            });
            let window = VideoWindow(
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    class,
                    w!(""),
                    WS_CHILD | WS_CLIPSIBLINGS,
                    0,
                    0,
                    1,
                    1,
                    Some(parent),
                    None,
                    Some(instance),
                    None,
                )?,
                Box::new(AtomicBool::new(false)),
            );
            SetWindowLongPtrW(
                window.0,
                GWLP_USERDATA,
                (&*window.1 as *const AtomicBool) as isize,
            );
            Ok(window)
        }
    }

    fn engine(&self, events: IMFMediaEngineNotify) -> Result<IMFMediaEngineEx> {
        unsafe {
            let factory: IMFMediaEngineClassFactory =
                CoCreateInstance(&CLSID_MFMediaEngineClassFactory, None, CLSCTX_INPROC_SERVER)?;
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 3)?;
            let attrs = attrs.unwrap();
            attrs.SetUnknown(&MF_MEDIA_ENGINE_CALLBACK, &events)?;
            attrs.SetUINT64(&MF_MEDIA_ENGINE_PLAYBACK_HWND, self.0.0 as u64)?;
            let engine = factory.CreateInstance(0, &attrs)?;
            let engine: IMFMediaEngineEx = engine.cast()?;
            engine.SetAutoPlay(false)?;
            Ok(engine)
        }
    }
}

/// Windows' streaming media engine owns playback timing, audio, and decoding.
/// Video is rendered into a child window inside Gavnel, without a CPU-frame upload loop.
pub struct Player {
    engine: IMFMediaEngineEx,
    window: VideoWindow,
    window_rect: std::cell::Cell<egui::Rect>,
    _foundation: Foundation,
    pub path: PathBuf,
    pub bookmarks: Vec<f64>,
    pub volume: f64,
    pub muted: bool,
    pub seek_preview: Option<f64>,
    error: Arc<AtomicU32>,
    pending_seek: std::cell::Cell<Option<f64>>,
    opening: Option<crossbeam_channel::Receiver<Result<source::Prepared>>>,
    open_error: Option<String>,
    pending_audio: Option<crate::media::TrackLabels>,
    autoplay: std::cell::Cell<bool>,
    first_frame: Arc<AtomicBool>,
}
impl Player {
    pub fn new(
        path: PathBuf,
        parent: HWND,
        ctx: egui::Context,
        visible: Arc<AtomicBool>,
    ) -> Result<Self> {
        unsafe {
            MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
            let foundation = Foundation;
            let window = VideoWindow::create(parent)?;
            let opening = source::prepare(path.clone(), ctx.clone())?;
            let error = Arc::new(AtomicU32::new(0));
            let first_frame = Arc::new(AtomicBool::new(false));
            let events: IMFMediaEngineNotify = Events {
                ctx,
                visible,
                error: error.clone(),
                first_frame: first_frame.clone(),
            }
            .into();
            let engine = window.engine(events)?;
            Ok(Self {
                engine,
                window,
                window_rect: std::cell::Cell::new(egui::Rect::NOTHING),
                _foundation: foundation,
                bookmarks: Vec::new(),
                path,
                volume: 1.0,
                muted: false,
                seek_preview: None,
                error,
                pending_seek: std::cell::Cell::new(None),
                opening: Some(opening),
                open_error: None,
                pending_audio: None,
                autoplay: std::cell::Cell::new(true),
                first_frame,
            })
        }
    }
    pub fn take_click(&self) -> bool {
        self.window.1.swap(false, Ordering::Relaxed)
    }
    pub fn ready(&self) -> bool {
        self.first_frame.load(Ordering::Acquire)
    }
    pub fn duration(&self) -> f64 {
        let d = unsafe { self.engine.GetDuration() };
        if d.is_finite() { d.max(0.0) } else { 0.0 }
    }
    pub fn position(&self) -> f64 {
        unsafe { self.engine.GetCurrentTime().max(0.0) }
    }
    pub fn paused(&self) -> bool {
        unsafe { self.engine.IsPaused().as_bool() }
    }
    pub fn ended(&self) -> bool {
        unsafe { self.engine.IsEnded().as_bool() }
    }
    fn starting(&self) -> bool {
        self.opening.is_some() || self.pending_audio.is_some()
    }
    pub fn play(&self) -> Result<()> {
        self.autoplay.set(true);
        if self.starting() {
            return Ok(());
        }
        unsafe {
            self.engine.Play()?;
        }
        Ok(())
    }
    pub fn pause(&self) -> Result<()> {
        self.autoplay.set(false);
        if self.starting() {
            return Ok(());
        }
        unsafe {
            self.engine.Pause()?;
        }
        Ok(())
    }
    pub fn toggle(&self) -> Result<()> {
        if self.starting() {
            self.autoplay.set(!self.autoplay.get());
            return Ok(());
        }
        if self.ended() {
            self.seek(0.0)?;
            self.play()
        } else if self.paused() {
            self.play()
        } else {
            self.pause()
        }
    }
    pub fn seek(&self, seconds: f64) -> Result<()> {
        if self.duration() <= 0.0 {
            self.pending_seek.set(Some(seconds.max(0.0)));
            return Ok(());
        }
        unsafe {
            self.engine
                .SetCurrentTime(seconds.clamp(0.0, self.duration()))?;
        }
        Ok(())
    }
    /// Selects the loaded clip's combined mix, then starts playback. A failed
    /// selection keeps Windows' default track rather than blocking playback.
    fn start_selected_audio(&mut self) -> Result<()> {
        let Some(labels) = self.pending_audio.take() else {
            return Ok(());
        };
        let _ = self.select_audio(&labels);
        if self.autoplay.get() {
            unsafe {
                self.engine.Play()?;
            }
        }
        Ok(())
    }
    fn select_audio(&self, labels: &crate::media::TrackLabels) -> Result<()> {
        unsafe {
            let majors = (0..self.engine.GetNumberOfStreams()?)
                .map(|index| {
                    let mut value = self.engine.GetStreamAttribute(index, &MF_MT_MAJOR_TYPE)?;
                    let major = PropVariantToGUID(&value);
                    let _ = PropVariantClear(&mut value);
                    Ok(major?)
                })
                .collect::<Result<Vec<_>>>()?;
            let audio = crate::media::audio_in_file_order(&majors);
            let Some(position) = labels.combined_position(audio.len()) else {
                return Ok(());
            };
            let target = audio[position];
            for index in audio {
                self.engine.SetStreamSelection(index, index == target)?;
            }
            self.engine.ApplyStreamSelections()?;
        }
        Ok(())
    }
    pub fn audio(&self) -> Result<()> {
        unsafe {
            self.engine.SetVolume(self.volume)?;
            self.engine.SetMuted(self.muted)?;
        }
        Ok(())
    }
    pub fn error(&self) -> Option<String> {
        if let Some(error) = &self.open_error {
            return Some(error.clone());
        }
        let error = self.error.load(Ordering::Relaxed);
        (error!=0).then(||format!("This clip could not be played (Windows media error 0x{error:08X}). Try opening it in your default player."))
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        unsafe {
            let _ = self.engine.Shutdown();
        }
    }
}

unsafe extern "system" fn video_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    unsafe {
        if message == WM_LBUTTONUP {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const AtomicBool;
            if !ptr.is_null() {
                (*ptr).store(true, Ordering::Relaxed);
            }
            return LRESULT(0);
        }
        if matches!(message, WM_KEYDOWN | WM_KEYUP)
            && matches!(wparam.0, 0x20 | 0x1B | 0x25 | 0x27 | 0x46 | 0x7A)
            && let Ok(parent) = GetParent(hwnd)
        {
            let _ = PostMessageW(Some(parent), message, wparam, lparam);
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, message, wparam, lparam)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pump() {
        unsafe {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }
    #[test]
    #[ignore = "requires Windows media playback; verifies native playback in an invisible test window"]
    fn native_playback_seeks_pauses_and_resumes() {
        check_playback(false, false);
    }
    #[test]
    #[ignore = "requires Windows media playback and a playback device"]
    fn native_playback_selects_combined_audio() {
        check_playback(true, false);
    }
    #[test]
    #[ignore = "requires Windows playback and the local FFmpeg fixture generator"]
    fn native_playback_long_clip() {
        check_playback(false, true);
    }
    fn check_playback(audio: bool, long: bool) {
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        let mut path = dir.path().join("native.mp4");
        crate::media::self_test_fixture(&path, audio).unwrap();
        if long {
            let output = dir.path().join("two-hours.mp4");
            let status = crate::media::tests::reference_command()
                .args(["-v", "error", "-stream_loop", "3599", "-i"])
                .arg(&path)
                .args(["-c", "copy"])
                .arg(&output)
                .status()
                .unwrap();
            assert!(status.success());
            path = output;
        }
        unsafe {
            let class = w!("Gavnel.NativePlaybackTest");
            let instance = HINSTANCE(
                windows::Win32::System::LibraryLoader::GetModuleHandleW(None)
                    .unwrap()
                    .0,
            );
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(video_window_proc),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            });
            let parent = VideoWindow(
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    class,
                    w!("Playback test"),
                    WS_OVERLAPPEDWINDOW,
                    0,
                    0,
                    640,
                    360,
                    None,
                    None,
                    Some(instance),
                    None,
                )
                .unwrap(),
                Box::new(AtomicBool::new(false)),
            );
            let start = std::time::Instant::now();
            let mut player = Player::new(
                path,
                parent.0,
                egui::Context::default(),
                Arc::new(AtomicBool::new(false)),
            )
            .unwrap();
            let setup = start.elapsed();
            assert_eq!(
                GetWindowLongW(player.window.0, GWL_STYLE) as u32 & WS_VISIBLE.0,
                0
            );
            assert!(player.starting());
            player.seek(0.75).unwrap();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut first_frame = None;
            while player.position() < 0.85 && std::time::Instant::now() < deadline {
                pump();
                player
                    .layout_cropped(
                        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(640.0, 360.0)),
                        1.0,
                        true,
                        Some([0.2, 0.2, 0.4, 0.5]),
                    )
                    .unwrap();
                if player.ready() {
                    first_frame.get_or_insert_with(|| start.elapsed());
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            eprintln!(
                "Duration {} s, player setup {setup:?}, first frame {first_frame:?}",
                player.duration()
            );
            if long {
                assert!(player.duration() > 7100.0);
            }
            assert!(player.error().is_none(), "{:?}", player.error());
            assert!(
                player.ready(),
                "The first decoded frame must be ready before showing video"
            );
            assert_ne!(
                GetWindowLongW(player.window.0, GWL_STYLE) as u32 & WS_VISIBLE.0,
                0
            );
            assert!(
                player.position() >= 0.75,
                "Deferred start seek did not apply"
            );
            if audio {
                assert!(player.engine.GetStreamSelection(1).unwrap().as_bool());
                assert!(!player.engine.GetStreamSelection(2).unwrap().as_bool());
                assert!(!player.engine.GetStreamSelection(3).unwrap().as_bool());
            }
            player.pause().unwrap();
            let position = player.position();
            for _ in 0..6 {
                pump();
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            assert!((player.position() - position).abs() < 0.06);
            player.play().unwrap();
            for _ in 0..12 {
                pump();
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            assert!(
                player.position() > position + 0.05,
                "Playback did not resume"
            );
            drop(player);
            drop(parent);
            CoUninitialize();
        }
    }
}
