use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

use anyhow::{anyhow, Result};

fn main() -> Result<()> {
    env_logger::Builder::from_default_env()
        .format_timestamp_millis()
        .init();

    let mp4_path = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("usage: decode_only <input.mp4>"))?;

    let (tx, rx) = crossbeam_channel::bounded(3);
    let stop = Arc::new(AtomicBool::new(false));
    let join = mp4_openh264::video::spawn_mp4_openh264_decode_thread(mp4_path, tx, stop.clone());

    let mut frames = 0usize;
    while let Ok(f) = rx.recv() {
        frames += 1;
        println!(
            "decoded frame #{:6} at sample {:6} | sync={} | {}x{} | dts={} pts={} | nalus={:?}",
            frames,
            f.sample_id,
            f.is_sync,
            f.width,
            f.height,
            f.dts,
            f.pts,
            f.nalus
        );
    }

    stop.store(true, Ordering::Relaxed);
    let _ = join.join();

    Ok(())
}
