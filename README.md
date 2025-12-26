# mp4_openh264

A small Rust project (PoC) that:
- demuxes an MP4 with the `mp4` crate,
- converts MP4/AVCC samples to Annex-B,
- decodes H.264 with `openh264` (DecodeFrame2),
- renders video frames to a `wgpu` surface via `winit`,
- we dont need ffmpeg or gstreamer anymore!

## Build

```bash
cargo build --release
```

## Run

### Video player (wgpu + winit)

```bash
RUST_LOG=info cargo run --release -- path/to/input.mp4
```

### Decode-only verifier (prints decode progress)

```bash
RUST_LOG=info cargo run --release --bin decode_only -- path/to/input.mp4
```
