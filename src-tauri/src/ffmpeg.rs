use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

/// Windows: hide the black console flash when spawning ffmpeg/ffprobe.
#[cfg(windows)]
pub fn hide_console(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
pub fn hide_console(_cmd: &mut Command) {}

/// Locate ffmpeg executable: PATH → next to app → %LOCALAPPDATA%/evscreen/bin
pub fn find_ffmpeg() -> Option<PathBuf> {
    if let Ok(p) = which("ffmpeg") {
        return Some(p);
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join("ffmpeg.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
            let candidate = dir.join("bin").join("ffmpeg.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    if let Some(data) = dirs::data_local_dir() {
        let candidate = data.join("evscreen").join("bin").join("ffmpeg.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }

    None
}

pub fn find_ffprobe() -> Option<PathBuf> {
    if let Some(ffmpeg) = find_ffmpeg() {
        if let Some(dir) = ffmpeg.parent() {
            let probe = dir.join("ffprobe.exe");
            if probe.is_file() {
                return Some(probe);
            }
        }
    }
    which("ffprobe").ok()
}

fn which(name: &str) -> Result<PathBuf, ()> {
    let path = std::env::var_os("PATH").ok_or(())?;
    for dir in std::env::split_paths(&path) {
        let full = dir.join(format!("{name}.exe"));
        if full.is_file() {
            return Ok(full);
        }
        let full = dir.join(name);
        if full.is_file() {
            return Ok(full);
        }
    }
    Err(())
}

pub async fn run_ffmpeg(args: &[String]) -> Result<(), String> {
    let bin = find_ffmpeg().ok_or_else(|| {
        "未找到 ffmpeg。请安装 ffmpeg 并加入 PATH，或将 ffmpeg.exe 放到 %LOCALAPPDATA%\\evscreen\\bin\\".to_string()
    })?;

    let mut cmd = Command::new(&bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    hide_console(&mut cmd);

    let output = cmd
        .output()
        .await
        .map_err(|e| format!("启动 ffmpeg 失败: {e}"))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail: String = stderr
            .lines()
            .rev()
            .take(12)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        Err(format!("ffmpeg 执行失败:\n{tail}"))
    }
}

pub async fn probe_duration(path: &Path) -> Result<f64, String> {
    let bin = find_ffprobe().ok_or_else(|| "未找到 ffprobe".to_string())?;
    let mut cmd = Command::new(&bin);
    cmd.args([
        "-v",
        "error",
        "-show_entries",
        "format=duration",
        "-of",
        "default=noprint_wrappers=1:nokey=1",
        path.to_string_lossy().as_ref(),
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    hide_console(&mut cmd);

    let output = cmd
        .output()
        .await
        .map_err(|e| format!("启动 ffprobe 失败: {e}"))?;

    if !output.status.success() {
        return Err("读取视频时长失败".into());
    }
    let s = String::from_utf8_lossy(&output.stdout).trim().to_string();
    s.parse::<f64>()
        .map_err(|_| format!("无法解析时长: {s}"))
}

pub fn ffmpeg_available() -> bool {
    find_ffmpeg().is_some()
}
