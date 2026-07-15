import { convertFileSrc, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { WebviewWindow } from "@tauri-apps/api/webviewWindow";
import { register, unregisterAll } from "@tauri-apps/plugin-global-shortcut";

type RecordMode = "fullscreen" | "region";
type RecorderState = "idle" | "recording" | "paused";

interface Region {
  x: number;
  y: number;
  width: number;
  height: number;
}

interface AppSettings {
  saveDir: string;
  fps: number;
  quality: string;
  resolution: string;
  recordSystemAudio: boolean;
  recordMicrophone: boolean;
  hotkeyToggle: string;
  hotkeyPause: string;
  showCountdown: boolean;
}

interface RecorderStatus {
  state: RecorderState;
  elapsedSecs: number;
  outputPath?: string | null;
  mode?: RecordMode | null;
  error?: string | null;
  warning?: string | null;
}

interface MediaItem {
  path: string;
  name: string;
  sizeBytes: number;
  sizeLabel: string;
  modifiedAt: string;
  durationSecs?: number | null;
}

let settings: AppSettings | null = null;
let mode: RecordMode = "fullscreen";
let region: Region | null = null;
let status: RecorderStatus = { state: "idle", elapsedSecs: 0 };
let selectedMedia: MediaItem | null = null;
let pollTimer: number | null = null;
let busy = false;

const $ = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;

function formatTime(secs: number): string {
  const s = Math.max(0, Math.floor(secs));
  const h = Math.floor(s / 3600);
  const m = Math.floor((s % 3600) / 60);
  const r = s % 60;
  return [h, m, r].map((n) => String(n).padStart(2, "0")).join(":");
}

function setMessage(el: HTMLElement, text: string, kind: "" | "ok" | "error" = "") {
  el.textContent = text;
  el.classList.remove("ok", "error");
  if (kind) el.classList.add(kind);
}

function applyStatus(s: RecorderStatus) {
  status = s;
  $("timer").textContent = formatTime(s.elapsedSecs);
  const pill = $("state-pill");
  const btnStart = $("btn-start") as HTMLButtonElement;
  const btnPause = $("btn-pause") as HTMLButtonElement;
  const btnStop = $("btn-stop") as HTMLButtonElement;
  pill.classList.remove("recording", "paused");

  if (s.state === "idle") {
    pill.textContent = "就绪";
    btnStart.textContent = "开始录制";
    // idle 时始终可点（busy 仅在操作过程中临时禁用，见 setBusy）
    btnStart.disabled = busy;
    btnPause.disabled = true;
    btnStop.disabled = true;
    btnPause.textContent = "暂停";
  } else if (s.state === "recording") {
    pill.textContent = "录制中";
    pill.classList.add("recording");
    btnStart.textContent = "录制中…";
    btnStart.disabled = true;
    btnPause.disabled = busy;
    btnStop.disabled = busy;
    btnPause.textContent = "暂停";
  } else {
    pill.textContent = "已暂停";
    pill.classList.add("paused");
    btnStart.textContent = "已暂停";
    btnStart.disabled = true;
    btnPause.disabled = busy;
    btnStop.disabled = busy;
    btnPause.textContent = "继续";
  }
}

/** 操作进行中临时锁按钮；结束后按当前 status 刷新 */
function setBusy(value: boolean) {
  busy = value;
  applyStatus(status);
}

async function refreshFfmpegBadge() {
  const info = await invoke<{ available: boolean; path?: string | null }>("check_ffmpeg");
  const badge = $("ffmpeg-badge");
  if (info.available) {
    badge.className = "badge ok";
    badge.textContent = `ffmpeg 已就绪`;
    badge.title = info.path || "";
  } else {
    badge.className = "badge warn";
    badge.textContent = "未找到 ffmpeg（见设置页）";
  }
}

async function loadSettings() {
  settings = await invoke<AppSettings>("get_settings");
  ($("chk-system") as HTMLInputElement).checked = settings.recordSystemAudio;
  ($("chk-mic") as HTMLInputElement).checked = settings.recordMicrophone;
  ($("set-save-dir") as HTMLInputElement).value = settings.saveDir;
  ($("set-fps") as HTMLSelectElement).value = String(settings.fps);
  ($("set-quality") as HTMLSelectElement).value = settings.quality;
  ($("set-resolution") as HTMLSelectElement).value = settings.resolution;
  ($("set-hotkey-toggle") as HTMLInputElement).value = settings.hotkeyToggle;
  ($("set-hotkey-pause") as HTMLInputElement).value = settings.hotkeyPause;
  ($("set-countdown") as HTMLInputElement).checked = settings.showCountdown;
  await setupHotkeys();
}

async function persistAudioFlags() {
  if (!settings) return;
  settings.recordSystemAudio = ($("chk-system") as HTMLInputElement).checked;
  settings.recordMicrophone = ($("chk-mic") as HTMLInputElement).checked;
  settings = await invoke<AppSettings>("update_settings", { settings });
}

async function setupHotkeys() {
  if (!settings) return;
  try {
    await unregisterAll();
  } catch {
    /* ignore */
  }
  try {
    await register(settings.hotkeyToggle, (event) => {
      if (event.state === "Pressed") void onToggleHotkey();
    });
    await register(settings.hotkeyPause, (event) => {
      if (event.state === "Pressed") void onPauseHotkey();
    });
  } catch (e) {
    console.warn("hotkey register failed", e);
  }
}

async function countdown(): Promise<boolean> {
  if (!settings?.showCountdown) return true;
  const overlay = $("countdown-overlay");
  const num = $("countdown-num");
  overlay.classList.remove("hidden");
  for (let i = 3; i >= 1; i--) {
    num.textContent = String(i);
    await new Promise((r) => setTimeout(r, 1000));
  }
  overlay.classList.add("hidden");
  return true;
}

async function startRecording() {
  if (busy || status.state !== "idle") return;
  if (mode === "region" && !region) {
    setMessage($("rec-message"), "请先选择录制区域", "error");
    await pickRegion();
    if (!region) return;
  }

  setBusy(true);
  try {
    await persistAudioFlags();
    await countdown();

    // Minimize main window so it is not in the capture (fullscreen)
    if (mode === "fullscreen") {
      try {
        await getCurrentWindow().minimize();
      } catch {
        /* ignore */
      }
    }

    const opts = {
      mode,
      region: mode === "region" ? region : null,
    };
    const s = await invoke<RecorderStatus>("start_recording", { opts });
    // 先写入状态，finally 里 setBusy(false) 会按 status 刷新按钮
    status = s;
    if (s.warning) {
      setMessage($("rec-message"), `正在录制…（${s.warning}）`, "");
    } else {
      setMessage($("rec-message"), "正在录制…", "ok");
    }
    startPolling();
  } catch (e) {
    setMessage($("rec-message"), String(e), "error");
    try {
      await getCurrentWindow().unminimize();
      await getCurrentWindow().setFocus();
    } catch {
      /* ignore */
    }
  } finally {
    setBusy(false);
  }
}

async function pauseOrResume() {
  if (busy) return;
  setBusy(true);
  try {
    if (status.state === "recording") {
      status = await invoke<RecorderStatus>("pause_recording");
      setMessage($("rec-message"), "已暂停", "");
    } else if (status.state === "paused") {
      status = await invoke<RecorderStatus>("resume_recording");
      setMessage($("rec-message"), "继续录制…", "ok");
    }
  } catch (e) {
    setMessage($("rec-message"), String(e), "error");
  } finally {
    setBusy(false);
  }
}

async function stopRecording() {
  if (busy || status.state === "idle") return;
  setBusy(true);
  try {
    const result = await invoke<{ path: string; status: RecorderStatus }>("stop_recording");
    // 先更新内存状态；finally 的 setBusy(false) 会恢复「开始录制」可点
    status = result.status ?? { state: "idle", elapsedSecs: 0 };
    // 后端若未带回完整 status，强制回到 idle，避免按钮卡死
    if (!status.state) {
      status = { state: "idle", elapsedSecs: 0 };
    }
    setMessage($("rec-message"), `已保存：${result.path}`, "ok");
    stopPolling();
    try {
      await getCurrentWindow().unminimize();
      await getCurrentWindow().setFocus();
    } catch {
      /* ignore */
    }
    void loadMediaList();
  } catch (e) {
    // 停止失败时也尽量回到可操作状态
    try {
      status = await invoke<RecorderStatus>("get_status");
    } catch {
      status = { state: "idle", elapsedSecs: 0 };
    }
    setMessage($("rec-message"), String(e), "error");
  } finally {
    setBusy(false);
  }
}

async function onToggleHotkey() {
  if (status.state === "idle") await startRecording();
  else await stopRecording();
}

async function onPauseHotkey() {
  if (status.state === "recording" || status.state === "paused") {
    await pauseOrResume();
  }
}

function startPolling() {
  stopPolling();
  pollTimer = window.setInterval(async () => {
    try {
      const s = await invoke<RecorderStatus>("get_status");
      applyStatus(s);
    } catch {
      /* ignore */
    }
  }, 500);
}

function stopPolling() {
  if (pollTimer != null) {
    clearInterval(pollTimer);
    pollTimer = null;
  }
}

async function pickRegion(): Promise<void> {
  return new Promise(async (resolve) => {
    const label = "region-picker";
    // Close existing if any
    try {
      const existing = await WebviewWindow.getByLabel(label);
      if (existing) await existing.close();
    } catch {
      /* ignore */
    }

    const unlistenSelected = await listen<Region>("region-selected", async (event) => {
      region = event.payload;
      $("region-text").textContent = `${region.x}, ${region.y} · ${region.width}×${region.height}`;
      $("region-info").classList.remove("hidden");
      unlistenSelected();
      unlistenCancelled();
      resolve();
    });

    const unlistenCancelled = await listen("region-cancelled", () => {
      unlistenSelected();
      unlistenCancelled();
      resolve();
    });

    const picker = new WebviewWindow(label, {
      url: "region.html",
      title: "选择录制区域",
      transparent: true,
      decorations: false,
      alwaysOnTop: true,
      fullscreen: true,
      skipTaskbar: true,
      resizable: false,
    });

    picker.once("tauri://error", (e) => {
      console.error(e);
      setMessage($("rec-message"), "无法打开区域选择窗口", "error");
      unlistenSelected();
      unlistenCancelled();
      resolve();
    });
  });
}

async function loadMediaList() {
  const list = $("media-list");
  try {
    const items = await invoke<MediaItem[]>("list_media");
    if (!items.length) {
      list.innerHTML = `<div class="empty">暂无录制文件</div>`;
      return;
    }
    list.innerHTML = "";
    for (const item of items) {
      const btn = document.createElement("button");
      btn.className = "media-item" + (selectedMedia?.path === item.path ? " active" : "");
      btn.innerHTML = `
        <div class="name">${escapeHtml(item.name)}</div>
        <div class="meta">${item.modifiedAt} · ${item.sizeLabel}${
          item.durationSecs != null ? ` · ${formatTime(item.durationSecs)}` : ""
        }</div>`;
      btn.addEventListener("click", () => void selectMedia(item));
      list.appendChild(btn);
    }
  } catch (e) {
    list.innerHTML = `<div class="empty">${escapeHtml(String(e))}</div>`;
  }
}

function escapeHtml(s: string) {
  return s
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;");
}

async function selectMedia(item: MediaItem) {
  selectedMedia = item;
  $("editor-empty").classList.add("hidden");
  $("editor-body").classList.remove("hidden");
  $("clip-name").textContent = item.name;

  document.querySelectorAll(".media-item").forEach((el) => {
    const name = el.querySelector(".name")?.textContent;
    el.classList.toggle("active", name === item.name);
  });

  const video = $("preview") as HTMLVideoElement;
  video.src = convertFileSrc(item.path);

  const duration =
    item.durationSecs && item.durationSecs > 0
      ? item.durationSecs
      : await new Promise<number>((resolve) => {
          video.onloadedmetadata = () => resolve(video.duration || 0);
          video.onerror = () => resolve(0);
        });

  $("clip-duration").textContent = formatTime(duration);
  const startInput = $("trim-start") as HTMLInputElement;
  const endInput = $("trim-end") as HTMLInputElement;
  const rangeStart = $("range-start") as HTMLInputElement;
  const rangeEnd = $("range-end") as HTMLInputElement;

  startInput.value = "0";
  endInput.value = duration.toFixed(1);
  rangeStart.value = "0";
  rangeEnd.value = "1000";
  $("label-in").textContent = "0.0s";
  $("label-out").textContent = `${duration.toFixed(1)}s`;

  (rangeStart as any)._duration = duration;
  (rangeEnd as any)._duration = duration;
  setMessage($("trim-message"), "");
}

function syncRangeFromInputs() {
  const duration = Number(($("range-start") as any)._duration || 0);
  if (duration <= 0) return;
  const start = Number(($("trim-start") as HTMLInputElement).value || 0);
  const end = Number(($("trim-end") as HTMLInputElement).value || 0);
  ($("range-start") as HTMLInputElement).value = String(Math.round((start / duration) * 1000));
  ($("range-end") as HTMLInputElement).value = String(Math.round((end / duration) * 1000));
  $("label-in").textContent = `${start.toFixed(1)}s`;
  $("label-out").textContent = `${end.toFixed(1)}s`;
}

function syncInputsFromRange() {
  const duration = Number(($("range-start") as any)._duration || 0);
  if (duration <= 0) return;
  let rs = Number(($("range-start") as HTMLInputElement).value);
  let re = Number(($("range-end") as HTMLInputElement).value);
  if (rs > re) [rs, re] = [re, rs];
  const start = (rs / 1000) * duration;
  const end = (re / 1000) * duration;
  ($("trim-start") as HTMLInputElement).value = start.toFixed(1);
  ($("trim-end") as HTMLInputElement).value = end.toFixed(1);
  $("label-in").textContent = `${start.toFixed(1)}s`;
  $("label-out").textContent = `${end.toFixed(1)}s`;
}

async function exportTrim() {
  if (!selectedMedia) return;
  const start = Number(($("trim-start") as HTMLInputElement).value);
  const end = Number(($("trim-end") as HTMLInputElement).value);
  setMessage($("trim-message"), "正在导出…");
  try {
    const out = await invoke<string>("trim_media", {
      input: selectedMedia.path,
      startSecs: start,
      endSecs: end,
      output: null,
    });
    setMessage($("trim-message"), `已导出：${out}`, "ok");
    await loadMediaList();
  } catch (e) {
    setMessage($("trim-message"), String(e), "error");
  }
}

function initTabs() {
  document.querySelectorAll(".nav-item").forEach((btn) => {
    btn.addEventListener("click", () => {
      const tab = (btn as HTMLElement).dataset.tab!;
      document.querySelectorAll(".nav-item").forEach((b) => b.classList.remove("active"));
      document.querySelectorAll(".tab").forEach((t) => t.classList.remove("active"));
      btn.classList.add("active");
      $(`tab-${tab}`).classList.add("active");
      if (tab === "library") void loadMediaList();
    });
  });
}

function initModeCards() {
  document.querySelectorAll(".mode-card").forEach((card) => {
    card.addEventListener("click", () => {
      document.querySelectorAll(".mode-card").forEach((c) => c.classList.remove("active"));
      card.classList.add("active");
      mode = (card as HTMLElement).dataset.mode as RecordMode;
      if (mode === "region") {
        $("region-info").classList.remove("hidden");
        if (!region) void pickRegion();
      } else {
        $("region-info").classList.add("hidden");
      }
    });
  });
}

async function init() {
  initTabs();
  initModeCards();

  $("btn-start").addEventListener("click", () => void startRecording());
  $("btn-pause").addEventListener("click", () => void pauseOrResume());
  $("btn-stop").addEventListener("click", () => void stopRecording());
  $("btn-pick-region").addEventListener("click", () => void pickRegion());
  $("chk-system").addEventListener("change", () => void persistAudioFlags());
  $("chk-mic").addEventListener("change", () => void persistAudioFlags());

  $("btn-refresh").addEventListener("click", () => void loadMediaList());
  $("btn-open-dir").addEventListener("click", () => void invoke("open_save_dir"));
  $("btn-export-trim").addEventListener("click", () => void exportTrim());
  $("btn-delete").addEventListener("click", async () => {
    if (!selectedMedia) return;
    if (!confirm(`确定删除 ${selectedMedia.name}？`)) return;
    await invoke("delete_media", { path: selectedMedia.path });
    selectedMedia = null;
    $("editor-body").classList.add("hidden");
    $("editor-empty").classList.remove("hidden");
    await loadMediaList();
  });
  $("btn-reveal").addEventListener("click", async () => {
    if (!selectedMedia) return;
    await invoke("open_path", { path: selectedMedia.path });
  });

  $("btn-set-in").addEventListener("click", () => {
    const video = $("preview") as HTMLVideoElement;
    ($("trim-start") as HTMLInputElement).value = (video.currentTime || 0).toFixed(1);
    syncRangeFromInputs();
  });
  $("btn-set-out").addEventListener("click", () => {
    const video = $("preview") as HTMLVideoElement;
    ($("trim-end") as HTMLInputElement).value = (video.currentTime || 0).toFixed(1);
    syncRangeFromInputs();
  });
  $("trim-start").addEventListener("change", syncRangeFromInputs);
  $("trim-end").addEventListener("change", syncRangeFromInputs);
  $("range-start").addEventListener("input", syncInputsFromRange);
  $("range-end").addEventListener("input", syncInputsFromRange);

  $("btn-pick-dir").addEventListener("click", async () => {
    const dir = await open({ directory: true, multiple: false });
    if (typeof dir === "string") {
      ($("set-save-dir") as HTMLInputElement).value = dir;
    }
  });

  $("settings-form").addEventListener("submit", async (e) => {
    e.preventDefault();
    if (!settings) return;
    const next: AppSettings = {
      ...settings,
      saveDir: ($("set-save-dir") as HTMLInputElement).value,
      fps: Number(($("set-fps") as HTMLSelectElement).value),
      quality: ($("set-quality") as HTMLSelectElement).value,
      resolution: ($("set-resolution") as HTMLSelectElement).value,
      hotkeyToggle: ($("set-hotkey-toggle") as HTMLInputElement).value.trim() || "F9",
      hotkeyPause: ($("set-hotkey-pause") as HTMLInputElement).value.trim() || "F10",
      showCountdown: ($("set-countdown") as HTMLInputElement).checked,
      recordSystemAudio: ($("chk-system") as HTMLInputElement).checked,
      recordMicrophone: ($("chk-mic") as HTMLInputElement).checked,
    };
    try {
      settings = await invoke<AppSettings>("update_settings", { settings: next });
      await setupHotkeys();
      setMessage($("settings-message"), "已保存", "ok");
    } catch (err) {
      setMessage($("settings-message"), String(err), "error");
    }
  });

  await listen<RecorderStatus>("recorder-status", (e) => applyStatus(e.payload));
  await listen<string>("recording-saved", (e) => {
    setMessage($("rec-message"), `已保存：${e.payload}`, "ok");
    void loadMediaList();
  });
  await listen("hotkey-toggle", () => void onToggleHotkey());

  await loadSettings();
  await refreshFfmpegBadge();
  const s = await invoke<RecorderStatus>("get_status");
  applyStatus(s);
}

void init();
