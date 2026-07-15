# 轻录屏 (evscreen)

极其轻量的 Windows 桌面录屏工具（Tauri 2），支持全屏/区域录制、系统声与麦克风、录后裁剪。

## 功能（第一期 MVP）

- 全屏录制 / 区域录制
- 开始 · 暂停 · 继续 · 停止
- 系统声音 + 麦克风（可开关）
- 帧率 / 画质 / 分辨率预设
- 全局快捷键（默认 F9 / F10）
- 托盘常驻，关闭窗口最小化到托盘
- 素材库预览
- 入点/出点裁剪导出（ffmpeg）

## 依赖

1. **Rust** + **Visual Studio Build Tools (C++)**
2. **Node.js** 18+
3. **ffmpeg / ffprobe**（运行时必需）

### 安装 ffmpeg

任选其一：

```powershell
winget install Gyan.FFmpeg
```

或将 `ffmpeg.exe`、`ffprobe.exe` 放到：

```
%LOCALAPPDATA%\evscreen\bin\
```

## 开发

```powershell
npm install
npm run tauri dev
```

## 打包

```powershell
npm run tauri build
```

安装包输出在 `src-tauri/target/release/bundle/`。

## 技术栈

- 前端：Vite + TypeScript
- 桌面壳：Tauri 2
- 画面采集/编码/裁剪：ffmpeg（gdigrab）
- 音频：Windows 原生 WASAPI（系统声 loopback + 麦克风）
