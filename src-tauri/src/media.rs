use crate::ffmpeg::probe_duration;
use chrono::{DateTime, Local, TimeZone};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MediaItem {
    pub path: String,
    pub name: String,
    pub size_bytes: u64,
    pub size_label: String,
    pub modified_at: String,
    pub duration_secs: Option<f64>,
}

pub async fn list_recordings(dir: &str) -> Result<Vec<MediaItem>, String> {
    let path = PathBuf::from(dir);
    if !path.exists() {
        let _ = std::fs::create_dir_all(&path);
        return Ok(Vec::new());
    }

    let mut entries = tokio::fs::read_dir(&path)
        .await
        .map_err(|e| format!("读取目录失败: {e}"))?;

    let mut items = Vec::new();
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|e| e.to_string())?
    {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let ext = p
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if ext != "mp4" && ext != "mkv" && ext != "webm" && ext != "mov" {
            continue;
        }
        // skip temp segments
        if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
            if name.starts_with(".seg_") {
                continue;
            }
        }

        let meta = entry.metadata().await.map_err(|e| e.to_string())?;
        let size = meta.len();
        let modified = meta.modified().ok();
        let modified_at = format_system_time(modified);
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();

        let duration = probe_duration(&p).await.ok();

        items.push(MediaItem {
            path: p.to_string_lossy().to_string(),
            name,
            size_bytes: size,
            size_label: format_size(size),
            modified_at,
            duration_secs: duration,
        });
    }

    items.sort_by(|a, b| b.modified_at.cmp(&a.modified_at));
    Ok(items)
}

pub async fn trim_video(
    input: &str,
    start_secs: f64,
    end_secs: f64,
    output: Option<String>,
) -> Result<String, String> {
    if end_secs <= start_secs {
        return Err("结束时间必须大于开始时间".into());
    }
    let input_path = PathBuf::from(input);
    if !input_path.is_file() {
        return Err("输入文件不存在".into());
    }

    let out_path = if let Some(o) = output {
        PathBuf::from(o)
    } else {
        let stem = input_path
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "clip".into());
        let parent = input_path.parent().unwrap_or_else(|| Path::new("."));
        parent.join(format!(
            "{stem}_裁剪_{:.1}-{:.1}.mp4",
            start_secs, end_secs
        ))
    };

    // Prefer stream copy for speed; fallback re-encode if needed
    let args_copy = vec![
        "-y".into(),
        "-ss".into(),
        format!("{start_secs:.3}"),
        "-to".into(),
        format!("{end_secs:.3}"),
        "-i".into(),
        input_path.to_string_lossy().to_string(),
        "-c".into(),
        "copy".into(),
        "-avoid_negative_ts".into(),
        "make_zero".into(),
        out_path.to_string_lossy().to_string(),
    ];

    match crate::ffmpeg::run_ffmpeg(&args_copy).await {
        Ok(()) => Ok(out_path.to_string_lossy().to_string()),
        Err(_) => {
            let args_re = vec![
                "-y".into(),
                "-ss".into(),
                format!("{start_secs:.3}"),
                "-to".into(),
                format!("{end_secs:.3}"),
                "-i".into(),
                input_path.to_string_lossy().to_string(),
                "-c:v".into(),
                "libx264".into(),
                "-preset".into(),
                "veryfast".into(),
                "-crf".into(),
                "20".into(),
                "-c:a".into(),
                "aac".into(),
                "-b:a".into(),
                "128k".into(),
                out_path.to_string_lossy().to_string(),
            ];
            crate::ffmpeg::run_ffmpeg(&args_re).await?;
            Ok(out_path.to_string_lossy().to_string())
        }
    }
}

pub async fn delete_media(path: &str) -> Result<(), String> {
    let p = PathBuf::from(path);
    if p.is_file() {
        tokio::fs::remove_file(p)
            .await
            .map_err(|e| format!("删除失败: {e}"))?;
    }
    Ok(())
}

fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn format_system_time(t: Option<SystemTime>) -> String {
    match t {
        Some(st) => {
            let dt: DateTime<Local> = st.into();
            dt.format("%Y-%m-%d %H:%M:%S").to_string()
        }
        None => Local
            .timestamp_opt(0, 0)
            .single()
            .map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string())
            .unwrap_or_default(),
    }
}
