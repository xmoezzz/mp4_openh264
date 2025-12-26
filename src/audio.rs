use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use ringbuf::{HeapProd, HeapRb};
use ringbuf::traits::{Consumer, Producer, Split};

pub struct AudioOutput {
    prod: HeapProd<f32>,
    _stream: cpal::Stream,
    channels: usize,
}

impl AudioOutput {
    pub fn new() -> Result<Self> {
        let host = cpal::default_host();
        let dev = host
            .default_output_device()
            .ok_or_else(|| anyhow!("no default output device"))?;

        let supported = dev.default_output_config().context("default_output_config")?;
        let sample_rate = supported.sample_rate() as usize;
        let channels = supported.channels() as usize;

        // ~1s ringbuffer
        let cap = (sample_rate * channels).max(1024);
        let rb = HeapRb::<f32>::new(cap);
        let (mut prod, mut cons) = rb.split();

        let config = supported.config();
        let err_fn = |e| log::error!("audio stream error: {e}");

        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => dev.build_output_stream(
                &config,
                move |out: &mut [f32], _| {
                    for s in out.iter_mut() {
                        *s = cons.try_pop().unwrap_or(0.0);
                    }
                },
                err_fn,
                None,
            )?,
            cpal::SampleFormat::I16 => dev.build_output_stream(
                &config,
                move |out: &mut [i16], _| {
                    for s in out.iter_mut() {
                        let f = cons.try_pop().unwrap_or(0.0);
                        *s = (f.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                    }
                },
                err_fn,
                None,
            )?,
            cpal::SampleFormat::U16 => dev.build_output_stream(
                &config,
                move |out: &mut [u16], _| {
                    for s in out.iter_mut() {
                        let f = cons.try_pop().unwrap_or(0.0);
                        *s = ((f.clamp(-1.0, 1.0) * 0.5 + 0.5) * u16::MAX as f32) as u16;
                    }
                },
                err_fn,
                None,
            )?,
            other => return Err(anyhow!("unsupported sample format: {other:?}")),
        };

        stream.play()?;

        // Prime buffer with silence to avoid initial underflow clicks.
        for _ in 0..(channels * 256) {
            let _ = prod.try_push(0.0);
        }

        Ok(Self {
            prod,
            _stream: stream,
            channels,
        })
    }

    pub fn new_preferred(preferred_sr: u32, preferred_ch: u16) -> Result<Self> {
        let host = cpal::default_host();
        let dev = host.default_output_device().ok_or_else(|| anyhow!("no default output device"))?;

        let mut chosen: Option<cpal::SupportedStreamConfig> = None;
        for r in dev.supported_output_configs().context("supported_output_configs")? {
            if r.channels() != preferred_ch { continue; }

            if let Some(cfg) = r.try_with_sample_rate(preferred_sr) {
                chosen = Some(cfg);
                break;
            }
        }

        let supported = match chosen {
            Some(c) => c,
            None => dev.default_output_config().context("default_output_config")?,
        };

        let sample_rate = supported.sample_rate();
        let channels = supported.channels() as usize;
        let config = supported.config();

        let cap = (sample_rate as usize * channels).max(1024);
        let rb = HeapRb::<f32>::new(cap);
        let (mut prod, mut cons) = rb.split();

        let err_fn = |e| log::error!("audio stream error: {e}");
        let stream = match supported.sample_format() {
            cpal::SampleFormat::F32 => dev.build_output_stream(
                &config,
                move |out: &mut [f32], _| {
                    use ringbuf::traits::Consumer;
                    let n = cons.pop_slice(out);
                    out[n..].fill(0.0);
                },
                err_fn,
                None,
            )?,
            
            other => return Err(anyhow!("unsupported sample format: {other:?}")),
        };

        stream.play()?;

        Ok(Self { prod, _stream: stream, channels })
    }


    pub fn push_f32_interleaved(&mut self, samples: &[f32]) {
        for &s in samples {
            let _ = self.prod.try_push(s);
        }
    }

    pub fn push_f32_interleaved_blocking(&mut self, mut samples: &[f32]) {
        use ringbuf::traits::Producer;
        while !samples.is_empty() {
            let n = self.prod.push_slice(samples);
            samples = &samples[n..];
            if !samples.is_empty() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }


    pub fn channels(&self) -> usize {
        self.channels
    }
}
