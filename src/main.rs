use anyhow::{anyhow, Result};
use std::path::PathBuf;
use winit::event_loop::{ControlFlow, EventLoop};

fn main() -> Result<()> {
    env_logger::Builder::from_default_env()
        .format_timestamp_millis()
        .init();

    let mp4_path = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("usage: mp4_openh264_wgpu_player <input.mp4>"))?;

    let event_loop = EventLoop::new()?;
    event_loop.set_control_flow(ControlFlow::Poll);

    let mut app = mp4_openh264::app::App::new(mp4_path);
    event_loop.run_app(&mut app)?;

    Ok(())
}
