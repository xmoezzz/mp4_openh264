use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use winit::{
    application::ApplicationHandler,
    event::{ElementState, KeyEvent, WindowEvent},
    event_loop::ActiveEventLoop,
    keyboard::{KeyCode, PhysicalKey},
    window::{Window, WindowId},
};

use crate::{audio, renderer::Renderer, video};
use crate::spawn_audio::spawn_audio_decode;
use crate::spawn_audio::probe_audio_params;

pub struct App {
    mp4_path: PathBuf,

    window: Option<Arc<Window>>,
    window_id: Option<WindowId>,

    renderer: Option<Renderer>,
    video_rx: Option<crossbeam_channel::Receiver<video::VideoFrame>>,

    decoder_stop: Option<Arc<AtomicBool>>,
    _decoder_join: Option<std::thread::JoinHandle<()>>,

    _audio: Option<audio::AudioOutput>,
}

impl App {
    pub fn new(mp4_path: PathBuf) -> Self {
        Self {
            mp4_path,
            window: None,
            window_id: None,
            renderer: None,
            video_rx: None,
            decoder_stop: None,
            _decoder_join: None,
            _audio: None,
        }
    }

    fn shutdown(&mut self) {
        if let Some(stop) = &self.decoder_stop {
            stop.store(true, Ordering::Relaxed);
        }
        // Intentionally do not join decoder thread here; the process is exiting anyway.
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }

        let window = Arc::new(
            event_loop
                .create_window(
                    Window::default_attributes()
                        .with_title("mp4_openh264")
                        .with_inner_size(winit::dpi::LogicalSize::new(1024.0, 640.0)),
                )
                .expect("create window"),
        );

        let window_id = window.id();

        let renderer = match pollster::block_on(Renderer::new(window.clone())) {
            Ok(r) => r,
            Err(e) => {
                log::error!("failed to init renderer: {e:?}");
                event_loop.exit();
                return;
            }
        };

        let (preferred_sr, preferred_ch) = probe_audio_params(&self.mp4_path).unwrap_or((44100, 2));

        // let audio = match audio::AudioOutput::new() {
        let audio = match audio::AudioOutput::new_preferred(preferred_sr, preferred_ch) {
            Ok(a) => Some(a),
            Err(e) => {
                // Audio is optional; continue without it.
                log::warn!("audio init failed (continuing without audio): {e:?}");
                None
            }
        };
        if let Some(audio) = audio {
            let _ = spawn_audio_decode(self.mp4_path.clone(), audio);
        }

        let (tx, rx) = crossbeam_channel::bounded::<video::VideoFrame>(3);
        let stop = Arc::new(AtomicBool::new(false));
        let join = video::spawn_mp4_openh264_decode_thread(self.mp4_path.clone(), tx, stop.clone());

        self.window = Some(window);
        self.window_id = Some(window_id);
        self.renderer = Some(renderer);
        self.video_rx = Some(rx);
        self.decoder_stop = Some(stop);
        self._decoder_join = Some(join);
        // self._audio = audio;
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, window_id: WindowId, event: WindowEvent) {
        if Some(window_id) != self.window_id {
            return;
        }

        match event {
            WindowEvent::CloseRequested => {
                self.shutdown();
                event_loop.exit();
            }

            WindowEvent::Resized(size) => {
                if let Some(renderer) = self.renderer.as_mut() {
                    renderer.resize(size.width, size.height);
                }
            }

            WindowEvent::RedrawRequested => {
                let Some(renderer) = self.renderer.as_mut() else { return; };
                let Some(rx) = self.video_rx.as_ref() else { return; };

                // Drain at most a few frames per redraw; we always want the latest.
                let mut latest = None;
                for _ in 0..8 {
                    match rx.try_recv() {
                        Ok(f) => latest = Some(f),
                        Err(crossbeam_channel::TryRecvError::Empty) => break,
                        Err(crossbeam_channel::TryRecvError::Disconnected) => break,
                    }
                }

                if let Some(frame) = latest {
                    if let Err(e) = renderer.update_video_frame(&frame) {
                        log::error!("update frame failed: {e:?}");
                    }
                }

                if let Err(e) = renderer.render() {
                    // Surface errors can happen when resizing/minimizing; log and continue.
                    log::warn!("render error: {e:?}");
                }
            }

            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        physical_key: PhysicalKey::Code(KeyCode::Escape),
                        state: ElementState::Pressed,
                        ..
                    },
                ..
            } => {
                self.shutdown();
                event_loop.exit();
            }

            _ => {}
        }
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) {
        if let Some(w) = &self.window {
            w.request_redraw();
        }
    }
}
