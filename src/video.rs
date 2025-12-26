use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
    ptr::null_mut,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};

use anyhow::{anyhow, bail, Context, Result};
use mp4::{Mp4Sample, Mp4Track};
use openh264::decoder::Decoder;
use openh264_sys2::{SBufferInfo, DECODING_STATE};

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use crate::yuv;

pub type Mp4ReadStream = std::fs::File;
pub type Mp4Reader<S> = Arc<Mutex<mp4::Mp4Reader<S>>>;

#[derive(Debug)]
struct PendingMeta {
    pts: u64,
    sample_id: u32,
    is_sync: bool,
    nalus: Vec<(u8, usize)>,
}

/// A minimal frame type (tight planes, no stride padding).
#[derive(Debug, Clone)]
pub struct I420Frame {
    pub width: usize,
    pub height: usize,
    pub y: Vec<u8>,
    pub u: Vec<u8>,
    pub v: Vec<u8>,
    pub ts: i64,
}

#[derive(Debug)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub dts: u64,
    pub pts: u64,
    pub sample_id: u32,
    pub is_sync: bool,
    pub nalus: Vec<(u8, usize)>,
}

pub fn ticks_to_duration(pts: u64, timescale: u32) -> std::time::Duration {
    let nanos = (pts as u128) * 1_000_000_000u128 / (timescale as u128);
    std::time::Duration::from_nanos(nanos.min(u64::MAX as u128) as u64)
}


pub struct Mp4TrackReader<S: Read + Seek> {
    mp4: Mp4Reader<S>,
    track_id: u32,
    samples_position: u32,
    samples_count: u32,
}

impl<S: Read + Seek> Mp4TrackReader<S> {
    pub fn new(mp4: Mp4Reader<S>, track_id: u32) -> Result<Self> {
        let mp4_guard = mp4.lock().unwrap();

        let track = mp4_guard
            .tracks()
            .get(&track_id)
            .context("Could not find specified track")?;

        let samples_count = track.sample_count();
        drop(mp4_guard);

        Ok(Self {
            mp4,
            track_id,
            samples_position: 1,
            samples_count,
        })
    }

    pub fn get_mp4_track_info<R>(&self, f: impl FnOnce(&Mp4Track) -> R) -> R {
        let mp4 = self.mp4.lock().unwrap();
        let track = mp4.tracks().get(&self.track_id).unwrap();
        f(track)
    }

    /// Returns (sample_id, sample). Sample IDs start at 1.
    pub fn next_sample(&mut self) -> Result<Option<(u32, Mp4Sample)>> {
        if self.samples_position > self.samples_count {
            return Ok(None);
        }

        let mut mp4 = self.mp4.lock().unwrap();
        let pos = self.samples_position;
        let sample = mp4
            .read_sample(self.track_id, pos)
            .with_context(|| format!("Reading sample {} of track {}", pos, self.track_id))?
            .ok_or_else(|| {
                anyhow!(
                    "mp4 crate indicated end-of-stream at sample {}, but we expected it to exist",
                    pos
                )
            })?;

        self.samples_position += 1;
        Ok(Some((pos, sample)))
    }
}

fn stream_len(stream: &mut impl Seek) -> Result<u64> {
    let old_pos = stream.stream_position()?;
    let len = stream.seek(SeekFrom::End(0))?;
    if old_pos != len {
        stream.seek(SeekFrom::Start(old_pos))?;
    }
    Ok(len)
}

pub struct Mp4<S: Read + Seek> {
    pub reader: Mp4Reader<S>,
    pub video_track: Mp4TrackReader<S>,
    pub audio_track: Option<Mp4TrackReader<S>>,
}

impl<S: Read + Seek> Mp4<S> {
    pub fn new(mut reader: S) -> Result<Self> {
        let size = stream_len(&mut reader).context("Getting the length of a stream")?;
        let mp4 =
            mp4::Mp4Reader::read_header(reader, size).context("Reading the MP4 file headers")?;

        let tracks = mp4
            .tracks()
            .iter()
            .map(|(_, track)| -> Result<_> {
                let ty = track.track_type()?;
                Ok((track.track_id(), ty))
            })
            .collect::<Result<Vec<_>>>()?;

        let video_track_id = tracks
            .iter()
            .find(|(_, ty)| *ty == mp4::TrackType::Video)
            .map(|(id, _)| *id)
            .ok_or_else(|| anyhow!("No video track found"))?;

        let audio_track_id = tracks
            .iter()
            .find(|(_, ty)| *ty == mp4::TrackType::Audio)
            .map(|(id, _)| *id);

        let reader = Arc::new(Mutex::new(mp4));

        let video_track = Mp4TrackReader::new(reader.clone(), video_track_id)
            .context("Opening mp4 video track")?;
        let audio_track = audio_track_id
            .map(|audio_track_id| {
                Mp4TrackReader::new(reader.clone(), audio_track_id)
                    .context("Opening mp4 audio track")
            })
            .transpose()?;

        Ok(Self {
            reader,
            video_track,
            audio_track,
        })
    }
}

#[derive(Clone)]
struct H264ParamSets {
    sps: Vec<u8>,
    pps: Vec<u8>,
}

fn build_paramset_prefix(ps: &H264ParamSets) -> Vec<u8> {
    let mut v = Vec::with_capacity(ps.sps.len() + ps.pps.len() + 16);
    v.extend_from_slice(&[0, 0, 0, 1]);
    v.extend_from_slice(&ps.sps);
    v.extend_from_slice(&[0, 0, 0, 1]);
    v.extend_from_slice(&ps.pps);
    v
}

fn looks_like_annexb(bytes: &[u8]) -> bool {
    bytes.windows(4).any(|w| w == [0, 0, 0, 1]) || bytes.windows(3).any(|w| w == [0, 0, 1])
}

fn detect_avcc_len_size(sample: &[u8]) -> Result<usize> {
    // Best-effort heuristic: try 4 first, then 2, then 1, and accept the one that parses exactly.
    for &len_size in &[4usize, 2, 1] {
        if avcc_to_annexb(sample, len_size).is_ok() {
            return Ok(len_size);
        }
    }
    bail!("failed to detect AVCC length_size from first sample");
}

fn avcc_to_annexb(sample: &[u8], len_size: usize) -> Result<(Vec<u8>, Vec<(u8, usize)>)> {
    let mut out = Vec::with_capacity(sample.len() + 64);
    let mut nalus: Vec<(u8, usize)> = Vec::new();

    let mut pos = 0usize;
    while pos + len_size <= sample.len() {
        let nalu_len = match len_size {
            4 => u32::from_be_bytes(sample[pos..pos + 4].try_into().unwrap()) as usize,
            2 => u16::from_be_bytes(sample[pos..pos + 2].try_into().unwrap()) as usize,
            1 => sample[pos] as usize,
            _ => bail!("unsupported len_size={}", len_size),
        };
        pos += len_size;

        if nalu_len == 0 {
            bail!("zero-length NAL in AVCC sample");
        }
        if pos + nalu_len > sample.len() {
            bail!(
                "truncated AVCC sample: need {} bytes at pos {}, sample_len={}",
                nalu_len,
                pos,
                sample.len()
            );
        }

        let nalu = &sample[pos..pos + nalu_len];
        let nal_type = nalu[0] & 0x1f;
        nalus.push((nal_type, nalu_len));

        // 4-byte start code
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nalu);

        pos += nalu_len;
    }

    if pos != sample.len() {
        bail!("AVCC parse ended at pos {}, sample_len={}", pos, sample.len());
    }

    Ok((out, nalus))
}

/// Decode via OpenH264 DecodeFrame2 (handles reordering; unlike DecodeFrameNoDelay).
fn decode_frame2_copy_out(decoder: &mut Decoder, annexb: &[u8], ts: i64) -> Result<Option<I420Frame>> {
    unsafe {
        let raw = decoder.raw_api();

        let mut dst: [*mut u8; 3] = [null_mut(), null_mut(), null_mut()];
        let mut info: SBufferInfo = std::mem::zeroed();
        info.uiInBsTimeStamp = ts as u64;

        let st: DECODING_STATE = raw.decode_frame2(
            annexb.as_ptr(),
            annexb.len() as i32,
            dst.as_mut_ptr(),
            &mut info,
        );

        // dsFramePending means "need more input before producing a frame".
        if st != openh264_sys2::dsErrorFree && st != openh264_sys2::dsFramePending {
            bail!("OpenH264 DecodeFrame2 error: native={:?}", st);
        }

        if info.iBufferStatus == 0 {
            return Ok(None);
        }

        // OpenH264 outputs I420 by default here.
        let sys = info.UsrData.sSystemBuffer;
        let width = sys.iWidth as usize;
        let height = sys.iHeight as usize;

        let stride_y = sys.iStride[0] as usize;
        let stride_u = sys.iStride[1] as usize;
        let stride_v = sys.iStride[1] as usize; // usually same as U

        if dst[0].is_null() || dst[1].is_null() || dst[2].is_null() {
            bail!("OpenH264 returned iBufferStatus=1 but dst pointers are null");
        }

        // Tight planes (no stride padding kept)
        let mut y = vec![0u8; width * height];
        let mut u = vec![0u8; (width / 2) * (height / 2)];
        let mut v = vec![0u8; (width / 2) * (height / 2)];

        // Copy Y
        for row in 0..height {
            let src = dst[0].add(row * stride_y);
            let dst_row = &mut y[row * width..(row + 1) * width];
            std::ptr::copy_nonoverlapping(src, dst_row.as_mut_ptr(), width);
        }

        // Copy U/V
        let chroma_h = height / 2;
        let chroma_w = width / 2;
        for row in 0..chroma_h {
            let src_u = dst[1].add(row * stride_u);
            let src_v = dst[2].add(row * stride_v);

            let dst_u = &mut u[row * chroma_w..(row + 1) * chroma_w];
            let dst_v = &mut v[row * chroma_w..(row + 1) * chroma_w];

            std::ptr::copy_nonoverlapping(src_u, dst_u.as_mut_ptr(), chroma_w);
            std::ptr::copy_nonoverlapping(src_v, dst_v.as_mut_ptr(), chroma_w);
        }

        let out_ts = info.uiInBsTimeStamp as i64;

        Ok(Some(I420Frame {
            width,
            height,
            y,
            u,
            v,
            ts,
        }))
    }
}

fn flush_all(decoder: &mut Decoder) -> Result<Vec<I420Frame>> {
    let mut out = Vec::new();
    unsafe {
        let raw = decoder.raw_api();

        loop {
            let mut dst: [*mut u8; 3] = [null_mut(), null_mut(), null_mut()];
            let mut info: SBufferInfo = std::mem::zeroed();

            let st: DECODING_STATE = raw.flush_frame(dst.as_mut_ptr(), &mut info);
            if st != openh264_sys2::dsErrorFree && st != openh264_sys2::dsFramePending {
                bail!("OpenH264 FlushFrame error: native={:?}", st);
            }

            if info.iBufferStatus == 0 {
                break;
            }

            let sys = info.UsrData.sSystemBuffer;
            let width = sys.iWidth as usize;
            let height = sys.iHeight as usize;

            let stride_y = sys.iStride[0] as usize;
            let stride_u = sys.iStride[1] as usize;
            let stride_v = sys.iStride[1] as usize;

            let mut y = vec![0u8; width * height];
            let mut u = vec![0u8; (width / 2) * (height / 2)];
            let mut v = vec![0u8; (width / 2) * (height / 2)];

            for row in 0..height {
                let src = dst[0].add(row * stride_y);
                let dst_row = &mut y[row * width..(row + 1) * width];
                std::ptr::copy_nonoverlapping(src, dst_row.as_mut_ptr(), width);
            }

            let chroma_h = height / 2;
            let chroma_w = width / 2;
            for row in 0..chroma_h {
                let src_u = dst[1].add(row * stride_u);
                let src_v = dst[2].add(row * stride_v);

                let dst_u = &mut u[row * chroma_w..(row + 1) * chroma_w];
                let dst_v = &mut v[row * chroma_w..(row + 1) * chroma_w];

                std::ptr::copy_nonoverlapping(src_u, dst_u.as_mut_ptr(), chroma_w);
                std::ptr::copy_nonoverlapping(src_v, dst_v.as_mut_ptr(), chroma_w);
            }

            out.push(I420Frame {
                width,
                height,
                y,
                u,
                v,
                ts: info.uiInBsTimeStamp as i64,
            });
        }
    }

    Ok(out)
}

pub fn spawn_mp4_openh264_decode_thread(
    mp4_path: PathBuf,
    tx: crossbeam_channel::Sender<VideoFrame>,
    stop: Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    std::thread::Builder::new()
        .name("mp4-openh264-decode".to_string())
        .spawn(move || {
            if let Err(e) = decode_loop(&mp4_path, tx, stop) {
                log::error!("decode thread exited with error: {e:?}");
            }
        })
        .expect("spawn decode thread")
}

fn decode_loop(
    mp4_path: &PathBuf,
    tx: crossbeam_channel::Sender<VideoFrame>,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    let path_s = mp4_path.to_string_lossy().to_string();
    let f = File::open(mp4_path).with_context(|| format!("open {}", path_s))?;
    let mut mp4 = Mp4::new(f).context("parse mp4")?;

    // Pull H.264 parameter sets from mp4 track (copy to Vec to avoid lifetimes)
    let (timescale, ps) = mp4.video_track.get_mp4_track_info(|t| -> Result<_> {
        let timescale = t.timescale();
        let sps = t
            .sequence_parameter_set()
            .context("read SPS from avcC")?
            .to_vec();
        let pps = t
            .picture_parameter_set()
            .context("read PPS from avcC")?
            .to_vec();
        Ok((timescale, H264ParamSets { sps, pps }))
    })?;

    log::info!("video timescale={}", timescale);

    let mut decoder = Decoder::new().context("create openh264 decoder")?;

    // Feed SPS/PPS once at the beginning (AnnexB)
    let prefix = build_paramset_prefix(&ps);
    let _ = decode_frame2_copy_out(&mut decoder, &prefix, 0)?;

    let mut len_size: Option<usize> = None;
    let mut decoded_frames = 0usize;

    let mut pending: BTreeMap<u64, PendingMeta> = BTreeMap::new();

    let mut t0_instant: Option<Instant> = None;
    let mut p0_pts: Option<Duration> = None;

    while let Some((sample_id, sample)) = mp4.video_track.next_sample()? {
        if stop.load(Ordering::Relaxed) {
            break;
        }

        let bytes = sample.bytes.as_ref();

        let dts = sample.start_time; // decode time units (timescale)
        let pts = (sample.start_time as i64 + sample.rendering_offset as i64) as u64; // may differ if B-frames exist

        if len_size.is_none() && !looks_like_annexb(bytes) {
            len_size = Some(detect_avcc_len_size(bytes)?);
            log::info!("detected AVCC length_size={}", len_size.unwrap());
        }

        let len_size = len_size.expect("len_size must be determined once from avcC or first sample");

        let (mut au, nalus) = avcc_to_annexb(bytes, len_size)
            .with_context(|| format!("avcc_to_annexb failed at sample {}", sample_id))?;

        if nalus.is_empty() {
            bail!(
                "AVCC parse produced 0 NALUs at sample {} (len_size={}, sample_len={}, head={:02x?})",
                sample_id,
                len_size,
                bytes.len(),
                &bytes[..bytes.len().min(16)]
            );
        }

        // For sync samples, prepend SPS/PPS again (helps decoder resync on IDR)
        if sample.is_sync {
            let mut tmp = Vec::with_capacity(prefix.len() + au.len());
            tmp.extend_from_slice(&prefix);
            tmp.append(&mut au);
            au = tmp;
        }

        pending.insert(
            pts,
            PendingMeta {
                pts,
                sample_id,
                is_sync: sample.is_sync,
                nalus: nalus.clone(),
            },
        );

        match decode_frame2_copy_out(&mut decoder, &au, dts as i64) {
            Ok(Some(frame)) => {
                decoded_frames += 1;

                let out_dts = frame.ts as u64;

                let meta = pending
                    .remove(&out_dts)
                    .ok_or_else(|| anyhow!("no pending meta for out_dts={out_dts}"))?;

                let out_pts = meta.pts;
                let out_pts_dur = ticks_to_duration(out_pts, timescale);

                if t0_instant.is_none() {
                    t0_instant = Some(Instant::now());
                    p0_pts = Some(out_pts_dur);
                }
                let deadline = t0_instant.unwrap() + out_pts_dur.saturating_sub(p0_pts.unwrap());
                let now = Instant::now();
                if deadline > now {
                    std::thread::sleep(deadline - now);
                }

                let rgba = yuv::i420_to_rgba(frame.width, frame.height, &frame.y, &frame.u, &frame.v);

                let vf = VideoFrame {
                    width: frame.width as u32,
                    height: frame.height as u32,
                    rgba,
                    dts: out_dts,
                    pts: out_pts,
                    sample_id: meta.sample_id,
                    is_sync: meta.is_sync,
                    nalus: meta.nalus,
                };

                if tx.send(vf).is_err() {
                    break;
                }

                if decoded_frames.is_multiple_of(60) {
                    log::info!(
                        "decoded {} frames (latest out_dts={}, out_pts={})",
                        decoded_frames,
                        out_dts,
                        out_pts
                    );
                }
            }
            Ok(None) => {
                // Normal: B-frame reordering can delay output.
            }
            Err(e) => {
                bail!(
                    "decode error at sample {}: {} (sample_len={}, sync={}, dts={}, pts={}, nalus={:?})",
                    sample_id,
                    e,
                    bytes.len(),
                    sample.is_sync,
                    dts,
                    pts,
                    nalus
                );
            }
        }

    }

    // Flush delayed frames
    // let flushed = flush_all(&mut decoder)?;
    // for f in flushed {
    //     if stop.load(Ordering::Relaxed) {
    //         break;
    //     }
    //     let rgba = yuv::i420_to_rgba(f.width, f.height, &f.y, &f.u, &f.v);
    //     let vf = VideoFrame {
    //         width: f.width as u32,
    //         height: f.height as u32,
    //         rgba,
    //         dts: f.ts as u64,
    //         pts: f.ts as u64,
    //         sample_id: 0,
    //         is_sync: false,
    //         nalus: vec![],
    //     };
    //     let _ = tx.send(vf);
    // }

    let flushed = flush_all(&mut decoder)?;
    for f in flushed {
        if stop.load(Ordering::Relaxed) {
            break;
        }

        let out_dts = f.ts as u64;
        let meta = pending
            .remove(&out_dts)
            .ok_or_else(|| anyhow!("no pending meta for flushed out_dts={out_dts}"))?;

        let out_pts = meta.pts;
        let out_pts_dur = ticks_to_duration(out_pts, timescale);

        if t0_instant.is_none() {
            t0_instant = Some(Instant::now());
            p0_pts = Some(out_pts_dur);
        }
        let deadline = t0_instant.unwrap() + out_pts_dur.saturating_sub(p0_pts.unwrap());
        let now = Instant::now();
        if deadline > now {
            std::thread::sleep(deadline - now);
        }

        let rgba = yuv::i420_to_rgba(f.width, f.height, &f.y, &f.u, &f.v);

        let vf = VideoFrame {
            width: f.width as u32,
            height: f.height as u32,
            rgba,
            dts: out_dts,
            pts: out_pts,
            sample_id: meta.sample_id,
            is_sync: meta.is_sync,
            nalus: meta.nalus,
        };

        let _ = tx.send(vf);
    }


    log::info!("decode loop done. total decoded frames={}", decoded_frames);
    Ok(())
}
