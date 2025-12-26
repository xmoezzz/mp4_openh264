use std::{fs::File, thread, time::Duration};
use anyhow::{Context, Result};
use symphonia::core::{
    audio::{AudioBufferRef, Signal},
    codecs::{Decoder, DecoderOptions},
    formats::{FormatOptions, FormatReader},
    io::MediaSourceStream,
    meta::MetadataOptions,
    probe::Hint,
};
use crate::audio::AudioOutput; 

/// Spawn a thread to decode audio track from the same MP4 file using Symphonia,
/// and continuously feed PCM samples into AudioOutput.
pub fn spawn_audio_decode(path: std::path::PathBuf, mut audio: AudioOutput) -> Result<()> {
    let file = File::open(path).context("open mp4 for symphonia")?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    hint.with_extension("mp4");

    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
        .context("probe mp4 format")?;

    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.sample_rate.is_some())
        .context("no audio track found")?;
    let track_id = track.id;

    let dec_opt = DecoderOptions { verify: false };
    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &dec_opt)
        .context("make decoder")?;

    thread::spawn(move || {
        let mut sample_buf = Vec::<f32>::new();
        let target_channels = audio.channels();

        loop {
            match format.next_packet() {
                Ok(packet) if packet.track_id() == track_id => {
                    match decoder.decode(&packet) {
                        Ok(AudioBufferRef::F32(buf)) => {
                            let chans = buf.spec().channels.count();
                            let frames = buf.frames();

                            sample_buf.clear();
                            sample_buf.reserve(frames * target_channels);

                            for f in 0..frames {
                                let mut sum = 0.0f32;
                                for ch in 0..chans.min(target_channels) {
                                    sum += buf.chan(ch)[f];
                                }
                                let s = sum / chans as f32;
                                for _ in 0..target_channels {
                                    sample_buf.push(s);
                                }
                            }

                            audio.push_f32_interleaved_blocking(&sample_buf);
                        }
                        Ok(AudioBufferRef::S16(buf)) => {
                            let chans = buf.spec().channels.count();
                            let frames = buf.frames();

                            sample_buf.clear();
                            sample_buf.reserve(frames * target_channels);

                            for f in 0..frames {
                                let mut sum = 0.0f32;
                                for ch in 0..chans.min(target_channels) {
                                    sum += buf.chan(ch)[f] as f32 / i16::MAX as f32;
                                }
                                let s = sum / chans as f32;
                                for _ in 0..target_channels {
                                    sample_buf.push(s);
                                }
                            }

                            audio.push_f32_interleaved_blocking(&sample_buf);
                        }
                        Ok(_) => {}
                        Err(_) => continue,
                    }
                }
                Ok(_) => continue,
                Err(_) => break, // EOF
            }

            // thread::sleep(Duration::from_millis(5));
        }
    });

    Ok(())
}

pub fn probe_audio_params(path: impl AsRef<std::path::Path>) -> Result<(u32, u16)> {
    let file = File::open(path).context("open for probe")?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    hint.with_extension("mp4");

    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
        .context("probe mp4")?;

    let format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.sample_rate.is_some())
        .context("no audio track")?;

    let sr = track.codec_params.sample_rate.unwrap();
    let ch = track
        .codec_params
        .channels
        .as_ref()
        .map(|c| c.count() as u16)
        .unwrap_or(2);

    Ok((sr, ch))
}
