use crate::audio_capture::AudioRecorder;
use crate::ffmpeg::{find_ffmpeg, hide_console, run_ffmpeg};
use crate::settings::AppSettings;
use chrono::Local;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::process::{Child, Command};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RecordMode {
    Fullscreen,
    Region,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Region {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum RecorderState {
    Idle,
    Recording,
    Paused,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecorderStatus {
    pub state: RecorderState,
    pub elapsed_secs: u64,
    pub output_path: Option<String>,
    pub mode: Option<RecordMode>,
    pub error: Option<String>,
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartOptions {
    pub mode: RecordMode,
    pub region: Option<Region>,
}

struct ActiveSession {
    child: Child,
    stdin: Option<tokio::process::ChildStdin>,
    segment_path: PathBuf,
    /// Raw video-only segment (before audio mux)
    video_path: PathBuf,
    audio: Option<AudioRecorder>,
    started_at: Instant,
}

struct Inner {
    state: RecorderState,
    mode: Option<RecordMode>,
    segments: Vec<SegmentPaths>,
    session: Option<ActiveSession>,
    final_output: Option<PathBuf>,
    error: Option<String>,
    warning: Option<String>,
    paused_elapsed: Duration,
}

#[derive(Clone)]
struct SegmentPaths {
    video: PathBuf,
    audio: Option<PathBuf>,
}

pub struct Recorder {
    inner: Mutex<Inner>,
}

impl Default for Recorder {
    fn default() -> Self {
        Self {
            inner: Mutex::new(Inner {
                state: RecorderState::Idle,
                mode: None,
                segments: Vec::new(),
                session: None,
                final_output: None,
                error: None,
                warning: None,
                paused_elapsed: Duration::ZERO,
            }),
        }
    }
}

impl Recorder {
    pub fn status(&self) -> RecorderStatus {
        let g = self.inner.lock();
        let elapsed = match g.state {
            RecorderState::Recording => {
                if let Some(s) = g.session.as_ref() {
                    g.paused_elapsed + s.started_at.elapsed()
                } else {
                    g.paused_elapsed
                }
            }
            RecorderState::Paused => g.paused_elapsed,
            RecorderState::Idle => Duration::ZERO,
        };
        RecorderStatus {
            state: g.state.clone(),
            elapsed_secs: elapsed.as_secs(),
            output_path: g
                .final_output
                .as_ref()
                .map(|p| p.to_string_lossy().to_string()),
            mode: g.mode.clone(),
            error: g.error.clone(),
            warning: g.warning.clone(),
        }
    }

    pub async fn start(
        self: &Arc<Self>,
        settings: &AppSettings,
        opts: StartOptions,
    ) -> Result<(), String> {
        {
            let g = self.inner.lock();
            if g.state != RecorderState::Idle {
                return Err("当前正在录制或已暂停".into());
            }
        }

        let save_dir = PathBuf::from(&settings.save_dir);
        std::fs::create_dir_all(&save_dir).map_err(|e| format!("创建保存目录失败: {e}"))?;

        let stamp = Local::now().format("%Y%m%d_%H%M%S");
        let final_path = save_dir.join(format!("录屏_{stamp}.mp4"));

        let (segment, warning) = spawn_segment(settings, &opts, &save_dir).await?;

        let mut g = self.inner.lock();
        g.state = RecorderState::Recording;
        g.mode = Some(opts.mode);
        g.segments.clear();
        g.segments.push(SegmentPaths {
            video: segment.video_path.clone(),
            audio: segment.audio.as_ref().map(|a| a.path().to_path_buf()),
        });
        g.session = Some(segment);
        g.final_output = Some(final_path);
        g.error = None;
        g.warning = warning;
        g.paused_elapsed = Duration::ZERO;
        Ok(())
    }

    pub async fn pause(&self) -> Result<(), String> {
        let mut session = {
            let mut g = self.inner.lock();
            if g.state != RecorderState::Recording {
                return Err("当前未在录制".into());
            }
            g.session
                .take()
                .ok_or_else(|| "无活动会话".to_string())?
        };

        let elapsed = session.started_at.elapsed();
        let audio_path = stop_session_media(&mut session).await?;

        // Update last segment audio path
        let mut g = self.inner.lock();
        if let Some(last) = g.segments.last_mut() {
            last.audio = audio_path;
        }
        g.paused_elapsed += elapsed;
        g.session = None;
        g.state = RecorderState::Paused;
        Ok(())
    }

    pub async fn resume(&self, settings: &AppSettings, last_opts: &StartOptions) -> Result<(), String> {
        {
            let g = self.inner.lock();
            if g.state != RecorderState::Paused {
                return Err("当前未暂停".into());
            }
        }

        let save_dir = PathBuf::from(&settings.save_dir);
        let (segment, warning) = spawn_segment(settings, last_opts, &save_dir).await?;

        let mut g = self.inner.lock();
        g.segments.push(SegmentPaths {
            video: segment.video_path.clone(),
            audio: segment.audio.as_ref().map(|a| a.path().to_path_buf()),
        });
        if let Some(w) = warning {
            g.warning = Some(w);
        }
        g.session = Some(segment);
        g.state = RecorderState::Recording;
        Ok(())
    }

    pub async fn stop(&self) -> Result<String, String> {
        let (session_opt, segments, final_path) = {
            let mut g = self.inner.lock();
            if g.state == RecorderState::Idle {
                return Err("当前没有录制任务".into());
            }
            let session = g.session.take();
            let segments = g.segments.clone();
            let final_path = g
                .final_output
                .clone()
                .ok_or_else(|| "缺少输出路径".to_string())?;
            if let Some(ref s) = session {
                g.paused_elapsed += s.started_at.elapsed();
            }
            g.state = RecorderState::Idle;
            g.mode = None;
            (session, segments, final_path)
        };

        let mut segments = segments;
        if let Some(mut session) = session_opt {
            let audio_path = stop_session_media(&mut session).await?;
            if let Some(last) = segments.last_mut() {
                last.audio = audio_path;
            }
        }

        tokio::time::sleep(Duration::from_millis(300)).await;

        // Mux each segment (video + optional audio) into temp mp4s, then concat
        let mut muxed: Vec<PathBuf> = Vec::new();
        for (i, seg) in segments.iter().enumerate() {
            if !seg.video.is_file() || file_size(&seg.video) < 1024 {
                continue;
            }
            let out = seg.video.with_extension(format!("mux{i}.mp4"));
            mux_av(&seg.video, seg.audio.as_deref(), &out).await?;
            let _ = std::fs::remove_file(&seg.video);
            if let Some(a) = &seg.audio {
                let _ = std::fs::remove_file(a);
            }
            muxed.push(out);
        }

        if muxed.is_empty() {
            let mut g = self.inner.lock();
            g.error = Some("录制文件为空".into());
            return Err("录制文件为空，可能 ffmpeg 启动失败或权限不足".into());
        }

        if muxed.len() == 1 {
            std::fs::rename(&muxed[0], &final_path)
                .or_else(|_| {
                    std::fs::copy(&muxed[0], &final_path).map(|_| {
                        let _ = std::fs::remove_file(&muxed[0]);
                    })
                })
                .map_err(|e| format!("保存文件失败: {e}"))?;
        } else {
            concat_segments(&muxed, &final_path).await?;
            for s in &muxed {
                let _ = std::fs::remove_file(s);
            }
        }

        let path_str = final_path.to_string_lossy().to_string();
        let mut g = self.inner.lock();
        g.segments.clear();
        g.final_output = Some(final_path);
        g.paused_elapsed = Duration::ZERO;
        g.session = None;
        Ok(path_str)
    }
}

async fn stop_session_media(session: &mut ActiveSession) -> Result<Option<PathBuf>, String> {
    // Stop audio first so length is close to video
    let audio_path = if let Some(audio) = session.audio.take() {
        match audio.stop() {
            Ok(p) => Some(p),
            Err(e) => {
                // Non-fatal: keep video
                eprintln!("audio stop: {e}");
                None
            }
        }
    } else {
        None
    };

    stop_ffmpeg(session).await?;
    Ok(audio_path)
}

async fn spawn_segment(
    settings: &AppSettings,
    opts: &StartOptions,
    save_dir: &Path,
) -> Result<(ActiveSession, Option<String>), String> {
    let ffmpeg = find_ffmpeg().ok_or_else(|| {
        "未找到 ffmpeg。请安装后加入 PATH，或将 ffmpeg.exe 放到 %LOCALAPPDATA%\\evscreen\\bin\\"
            .to_string()
    })?;

    let id = Uuid::new_v4();
    let video_path = save_dir.join(format!(".seg_{id}_v.mp4"));
    let audio_path = save_dir.join(format!(".seg_{id}_a.wav"));
    let args = build_video_args(settings, opts, &video_path)?;

    // Start audio (native WASAPI) — optional, non-fatal
    let mut warning = None;
    let audio = if settings.record_system_audio || settings.record_microphone {
        match AudioRecorder::start(
            audio_path.clone(),
            settings.record_system_audio,
            settings.record_microphone,
        ) {
            Ok(a) => Some(a),
            Err(e) => {
                warning = Some(format!("音频不可用，将仅录制画面: {e}"));
                None
            }
        }
    } else {
        None
    };

    let mut cmd = Command::new(&ffmpeg);
    cmd.args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    hide_console(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("启动 ffmpeg 失败: {e}"))?;

    let stdin = child.stdin.take();

    tokio::time::sleep(Duration::from_millis(500)).await;
    if let Ok(Some(status)) = child.try_wait() {
        // clean up audio
        drop(audio);
        let err = if let Some(mut stderr) = child.stderr.take() {
            use tokio::io::AsyncReadExt;
            let mut buf = String::new();
            let _ = stderr.read_to_string(&mut buf).await;
            buf
        } else {
            String::new()
        };
        let tail: String = err
            .lines()
            .rev()
            .take(12)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        return Err(format!(
            "ffmpeg 立即退出 (code {:?}):\n{tail}",
            status.code()
        ));
    }

    Ok((
        ActiveSession {
            child,
            stdin,
            segment_path: video_path.clone(),
            video_path,
            audio,
            started_at: Instant::now(),
        },
        warning,
    ))
}

async fn stop_ffmpeg(session: &mut ActiveSession) -> Result<(), String> {
    if let Some(mut stdin) = session.stdin.take() {
        let _ = stdin.write_all(b"q").await;
        let _ = stdin.flush().await;
        drop(stdin);
    }

    let timeout = Duration::from_secs(8);
    match tokio::time::timeout(timeout, session.child.wait()).await {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(e)) => Err(format!("等待 ffmpeg 结束失败: {e}")),
        Err(_) => {
            let _ = session.child.start_kill();
            let _ = session.child.wait().await;
            Ok(())
        }
    }
}

fn file_size(p: &Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

/// Video-only capture via gdigrab (works on all Windows ffmpeg builds).
fn build_video_args(
    settings: &AppSettings,
    opts: &StartOptions,
    output: &Path,
) -> Result<Vec<String>, String> {
    let mut args: Vec<String> = vec![
        "-y".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-f".into(),
        "gdigrab".into(),
        "-rtbufsize".into(),
        "256M".into(),
        "-framerate".into(),
        settings.fps.to_string(),
        "-draw_mouse".into(),
        "1".into(),
    ];

    match opts.mode {
        RecordMode::Fullscreen => {
            args.push("-i".into());
            args.push("desktop".into());
        }
        RecordMode::Region => {
            let r = opts
                .region
                .as_ref()
                .ok_or_else(|| "区域录制需要选择区域".to_string())?;
            let w = r.width.max(16) & !1;
            let h = r.height.max(16) & !1;
            args.extend([
                "-offset_x".into(),
                r.x.max(0).to_string(),
                "-offset_y".into(),
                r.y.max(0).to_string(),
                "-video_size".into(),
                format!("{w}x{h}"),
                "-i".into(),
                "desktop".into(),
            ]);
        }
    }

    let mut vf_parts: Vec<String> = Vec::new();
    if let Some(scale) = settings.scale_filter() {
        vf_parts.push(scale);
    }
    vf_parts.push("format=yuv420p".into());
    let vf = vf_parts.join(",");

    args.extend([
        "-an".into(),
        "-vf".into(),
        vf,
        "-c:v".into(),
        "libx264".into(),
        "-preset".into(),
        "veryfast".into(),
        "-crf".into(),
        settings.video_crf().to_string(),
        "-pix_fmt".into(),
        "yuv420p".into(),
        "-movflags".into(),
        "+faststart".into(),
        output.to_string_lossy().to_string(),
    ]);
    Ok(args)
}

async fn mux_av(video: &Path, audio: Option<&Path>, output: &Path) -> Result<(), String> {
    if let Some(a) = audio {
        if a.is_file() && file_size(a) > 44 {
            let args = vec![
                "-y".into(),
                "-i".into(),
                video.to_string_lossy().to_string(),
                "-i".into(),
                a.to_string_lossy().to_string(),
                "-c:v".into(),
                "copy".into(),
                "-c:a".into(),
                "aac".into(),
                "-b:a".into(),
                "160k".into(),
                "-shortest".into(),
                "-movflags".into(),
                "+faststart".into(),
                output.to_string_lossy().to_string(),
            ];
            return run_ffmpeg(&args).await;
        }
    }
    // Video only
    tokio::fs::copy(video, output)
        .await
        .map_err(|e| format!("复制视频失败: {e}"))?;
    Ok(())
}

async fn concat_segments(segments: &[PathBuf], output: &Path) -> Result<(), String> {
    let list_path = output.with_extension("concat.txt");
    let mut content = String::new();
    for s in segments {
        let p = s.to_string_lossy().replace('\\', "/").replace('\'', "'\\''");
        content.push_str(&format!("file '{p}'\n"));
    }
    tokio::fs::write(&list_path, content)
        .await
        .map_err(|e| e.to_string())?;

    let args = vec![
        "-y".into(),
        "-f".into(),
        "concat".into(),
        "-safe".into(),
        "0".into(),
        "-i".into(),
        list_path.to_string_lossy().to_string(),
        "-c".into(),
        "copy".into(),
        output.to_string_lossy().to_string(),
    ];

    let result = run_ffmpeg(&args).await;
    let _ = tokio::fs::remove_file(&list_path).await;
    result
}

pub struct LastOptions(pub Mutex<Option<StartOptions>>);

impl Default for LastOptions {
    fn default() -> Self {
        Self(Mutex::new(None))
    }
}
