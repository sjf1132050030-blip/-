//! Native Windows WASAPI capture (system loopback + microphone).
//! ffmpeg on many Windows builds has no wasapi demuxer, so we record audio here
//! and mux it with the video after stop.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use wasapi::{
    initialize_mta, DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat,
};

const SAMPLE_RATE: usize = 44100;
const CHANNELS: usize = 2;
const BITS: u16 = 16;

pub struct AudioRecorder {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<Result<(), String>>>,
    path: PathBuf,
}

impl AudioRecorder {
    pub fn start(path: PathBuf, system: bool, microphone: bool) -> Result<Self, String> {
        if !system && !microphone {
            return Err("未启用任何音频源".into());
        }

        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = Arc::clone(&stop);
        let out_path = path.clone();

        let handle = thread::Builder::new()
            .name("wasapi-capture".into())
            .spawn(move || capture_thread(out_path, system, microphone, stop_t))
            .map_err(|e| format!("启动音频线程失败: {e}"))?;

        // Brief wait to surface immediate init errors
        thread::sleep(Duration::from_millis(200));
        if handle.is_finished() {
            match handle.join() {
                Ok(Ok(())) => return Err("音频线程意外退出".into()),
                Ok(Err(e)) => return Err(e),
                Err(_) => return Err("音频线程崩溃".into()),
            }
        }

        Ok(Self {
            stop,
            handle: Some(handle),
            path,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn stop(mut self) -> Result<PathBuf, String> {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            match h.join() {
                Ok(Ok(())) => {}
                Ok(Err(e)) => return Err(e),
                Err(_) => return Err("音频线程崩溃".into()),
            }
        }
        if !self.path.is_file() || file_size(&self.path) < 44 + 1024 {
            return Err("音频文件为空或过短".into());
        }
        Ok(self.path.clone())
    }
}

impl Drop for AudioRecorder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn file_size(p: &Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

fn capture_thread(
    path: PathBuf,
    system: bool,
    microphone: bool,
    stop: Arc<AtomicBool>,
) -> Result<(), String> {
    // HRESULT — examples use .ok()?; treat failure as hard error
    if initialize_mta().is_err() {
        return Err("COM 初始化失败".into());
    }

    // Prefer system loopback when both requested (most common for screen recording).
    // If both: capture system on main path and optionally mix mic in a simple way.
    if system && microphone {
        capture_mixed(&path, &stop)
    } else if system {
        capture_one(&path, true, &stop)
    } else {
        capture_one(&path, false, &stop)
    }
}

fn capture_one(path: &Path, loopback: bool, stop: &AtomicBool) -> Result<(), String> {
    let enumerator =
        DeviceEnumerator::new().map_err(|e| format!("枚举音频设备失败: {e}"))?;

    let device_dir = if loopback {
        Direction::Render
    } else {
        Direction::Capture
    };
    let init_dir = if loopback {
        // Render device + Capture direction => WASAPI loopback (system sound)
        Direction::Capture
    } else {
        Direction::Capture
    };

    let device = enumerator
        .get_default_device(&device_dir)
        .map_err(|e| {
            if loopback {
                format!("无法打开默认播放设备（系统声音）: {e}")
            } else {
                format!("无法打开默认录音设备（麦克风）: {e}")
            }
        })?;

    let mut audio_client = device
        .get_iaudioclient()
        .map_err(|e| format!("打开 AudioClient 失败: {e}"))?;

    let desired = WaveFormat::new(32, 32, &SampleType::Float, SAMPLE_RATE as usize, CHANNELS, None);
    let blockalign = desired.get_blockalign() as usize;

    let (_def_time, min_time) = audio_client
        .get_device_period()
        .map_err(|e| format!("读取设备周期失败: {e}"))?;

    let mode = StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: min_time,
    };

    audio_client
        .initialize_client(&desired, &init_dir, &mode)
        .map_err(|e| format!("初始化音频流失败: {e}"))?;

    let h_event = audio_client
        .set_get_eventhandle()
        .map_err(|e| format!("创建音频事件失败: {e}"))?;

    let capture = audio_client
        .get_audiocaptureclient()
        .map_err(|e| format!("获取 CaptureClient 失败: {e}"))?;

    let buffer_frame_count = audio_client
        .get_buffer_size()
        .map_err(|e| format!("读取缓冲区大小失败: {e}"))?;

    let mut sample_queue: VecDeque<u8> = VecDeque::with_capacity(
        100 * blockalign * (1024 + 2 * buffer_frame_count as usize),
    );

    // Collect PCM i16 samples then write WAV at end (or stream-write with delayed header).
    let mut pcm_i16: Vec<i16> = Vec::with_capacity(SAMPLE_RATE * CHANNELS * 60);

    audio_client
        .start_stream()
        .map_err(|e| format!("启动音频流失败: {e}"))?;

    while !stop.load(Ordering::SeqCst) {
        // Drain available frames into queue
        if let Err(e) = capture.read_from_device_to_deque(&mut sample_queue) {
            // transient errors can happen; continue until stop
            let _ = e;
        }

        // Convert float32 LE chunks to i16
        while sample_queue.len() >= blockalign {
            // one frame = channels * f32
            let mut frame_bytes = vec![0u8; blockalign];
            for b in frame_bytes.iter_mut() {
                *b = sample_queue.pop_front().unwrap();
            }
            for ch in 0..CHANNELS {
                let off = ch * 4;
                let bits = u32::from_le_bytes([
                    frame_bytes[off],
                    frame_bytes[off + 1],
                    frame_bytes[off + 2],
                    frame_bytes[off + 3],
                ]);
                let f = f32::from_bits(bits);
                let s = (f.clamp(-1.0, 1.0) * 32767.0) as i16;
                pcm_i16.push(s);
            }
        }

        // Wait for next event (timeout so we can check stop flag)
        let _ = h_event.wait_for_event(50);
    }

    let _ = audio_client.stop_stream();
    write_wav_i16(path, SAMPLE_RATE as u32, CHANNELS as u16, &pcm_i16)
}

/// Capture system (loopback) and mic, mix 50/50 into one WAV.
fn capture_mixed(path: &Path, stop: &AtomicBool) -> Result<(), String> {
    // Simpler robust approach: system loopback only if mixed fails mic,
    // but try both in sequence for reliability — actually run loopback primary.
    // True dual-stream mix needs two clients; use loopback + mic threads into ring buffers.

    let stop_sys = Arc::new(AtomicBool::new(false));
    let stop_mic = Arc::new(AtomicBool::new(false));
    let (tx_sys, rx_sys) = std::sync::mpsc::sync_channel::<Vec<i16>>(32);
    let (tx_mic, rx_mic) = std::sync::mpsc::sync_channel::<Vec<i16>>(32);

    let s1 = Arc::clone(&stop_sys);
    let h_sys = thread::spawn(move || stream_to_channel(true, tx_sys, s1));
    let s2 = Arc::clone(&stop_mic);
    let h_mic = thread::spawn(move || stream_to_channel(false, tx_mic, s2));

    let mut pcm_i16: Vec<i16> = Vec::with_capacity(SAMPLE_RATE * CHANNELS * 60);
    let mut buf_sys: VecDeque<i16> = VecDeque::new();
    let mut buf_mic: VecDeque<i16> = VecDeque::new();

    while !stop.load(Ordering::SeqCst) {
        while let Ok(chunk) = rx_sys.try_recv() {
            buf_sys.extend(chunk);
        }
        while let Ok(chunk) = rx_mic.try_recv() {
            buf_mic.extend(chunk);
        }

        // Mix available pairs; if only one side has data, use it
        while !buf_sys.is_empty() || !buf_mic.is_empty() {
            let a = buf_sys.pop_front().unwrap_or(0) as i32;
            let b = buf_mic.pop_front().unwrap_or(0) as i32;
            let mixed = ((a + b) / 2).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
            pcm_i16.push(mixed);
            // Keep channels aligned: we push per-sample already interleaved from streams
            // stream_to_channel sends interleaved stereo samples, so this mixes sample-wise — OK.
            if buf_sys.is_empty() && buf_mic.is_empty() {
                break;
            }
            // avoid infinite if one is much longer: if one empty and other huge, drain with 0
            if (buf_sys.is_empty() && buf_mic.len() > SAMPLE_RATE / 5)
                || (buf_mic.is_empty() && buf_sys.len() > SAMPLE_RATE / 5)
            {
                // underrun on one side — continue mixing with silence already handled by unwrap_or(0)
            }
        }

        thread::sleep(Duration::from_millis(10));
    }

    stop_sys.store(true, Ordering::SeqCst);
    stop_mic.store(true, Ordering::SeqCst);
    let _ = h_sys.join();
    let _ = h_mic.join();

    // Drain remaining
    while let Ok(chunk) = rx_sys.try_recv() {
        for s in chunk {
            let b = buf_mic.pop_front().unwrap_or(0) as i32;
            pcm_i16.push(((s as i32 + b) / 2) as i16);
        }
    }
    while let Ok(chunk) = rx_mic.try_recv() {
        for s in chunk {
            pcm_i16.push(s);
        }
    }

    if pcm_i16.is_empty() {
        return Err("未采集到任何音频数据".into());
    }
    write_wav_i16(path, SAMPLE_RATE as u32, CHANNELS as u16, &pcm_i16)
}

fn stream_to_channel(
    loopback: bool,
    tx: std::sync::mpsc::SyncSender<Vec<i16>>,
    stop: Arc<AtomicBool>,
) -> Result<(), String> {
    let _ = initialize_mta();
    let enumerator =
        DeviceEnumerator::new().map_err(|e| format!("枚举设备失败: {e}"))?;
    let device_dir = if loopback {
        Direction::Render
    } else {
        Direction::Capture
    };
    let device = enumerator
        .get_default_device(&device_dir)
        .map_err(|e| format!("打开设备失败: {e}"))?;
    let mut audio_client = device
        .get_iaudioclient()
        .map_err(|e| format!("AudioClient: {e}"))?;

    let desired = WaveFormat::new(32, 32, &SampleType::Float, SAMPLE_RATE as usize, CHANNELS, None);
    let blockalign = desired.get_blockalign() as usize;
    let (_d, min_time) = audio_client
        .get_device_period()
        .map_err(|e| e.to_string())?;
    let mode = StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: min_time,
    };
    audio_client
        .initialize_client(&desired, &Direction::Capture, &mode)
        .map_err(|e| format!("init: {e}"))?;
    let h_event = audio_client.set_get_eventhandle().map_err(|e| e.to_string())?;
    let capture = audio_client
        .get_audiocaptureclient()
        .map_err(|e| e.to_string())?;
    let mut queue: VecDeque<u8> = VecDeque::new();
    audio_client.start_stream().map_err(|e| e.to_string())?;

    while !stop.load(Ordering::SeqCst) {
        let _ = capture.read_from_device_to_deque(&mut queue);
        let mut chunk = Vec::new();
        while queue.len() >= blockalign {
            let mut frame = vec![0u8; blockalign];
            for b in frame.iter_mut() {
                *b = queue.pop_front().unwrap();
            }
            for ch in 0..CHANNELS {
                let off = ch * 4;
                let bits = u32::from_le_bytes([
                    frame[off],
                    frame[off + 1],
                    frame[off + 2],
                    frame[off + 3],
                ]);
                let f = f32::from_bits(bits);
                chunk.push((f.clamp(-1.0, 1.0) * 32767.0) as i16);
            }
        }
        if !chunk.is_empty() {
            // Drop if consumer is slow
            let _ = tx.try_send(chunk);
        }
        let _ = h_event.wait_for_event(50);
    }
    let _ = audio_client.stop_stream();
    Ok(())
}

fn write_wav_i16(path: &Path, sample_rate: u32, channels: u16, samples: &[i16]) -> Result<(), String> {
    let mut f = BufWriter::new(File::create(path).map_err(|e| e.to_string())?);
    let data_bytes = samples.len() * 2;
    let byte_rate = sample_rate * channels as u32 * (BITS as u32 / 8);
    let block_align = channels * (BITS / 8);

    // RIFF header
    f.write_all(b"RIFF").map_err(|e| e.to_string())?;
    f.write_all(&(36 + data_bytes as u32).to_le_bytes())
        .map_err(|e| e.to_string())?;
    f.write_all(b"WAVE").map_err(|e| e.to_string())?;

    // fmt chunk
    f.write_all(b"fmt ").map_err(|e| e.to_string())?;
    f.write_all(&16u32.to_le_bytes()).map_err(|e| e.to_string())?; // chunk size
    f.write_all(&1u16.to_le_bytes()).map_err(|e| e.to_string())?; // PCM
    f.write_all(&channels.to_le_bytes()).map_err(|e| e.to_string())?;
    f.write_all(&sample_rate.to_le_bytes()).map_err(|e| e.to_string())?;
    f.write_all(&byte_rate.to_le_bytes()).map_err(|e| e.to_string())?;
    f.write_all(&block_align.to_le_bytes()).map_err(|e| e.to_string())?;
    f.write_all(&BITS.to_le_bytes()).map_err(|e| e.to_string())?;

    // data chunk
    f.write_all(b"data").map_err(|e| e.to_string())?;
    f.write_all(&(data_bytes as u32).to_le_bytes())
        .map_err(|e| e.to_string())?;
    for s in samples {
        f.write_all(&s.to_le_bytes()).map_err(|e| e.to_string())?;
    }
    f.flush().map_err(|e| e.to_string())?;
    Ok(())
}
