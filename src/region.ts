import { emit, once } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";

type Region = { x: number; y: number; width: number; height: number };

const selection = document.getElementById("selection") as HTMLDivElement;
const sizeTag = document.getElementById("size-tag") as HTMLDivElement;
const win = getCurrentWindow();

let dragging = false;
let startX = 0;
let startY = 0;
let current: Region | null = null;

function updateSelection(x1: number, y1: number, x2: number, y2: number) {
  const left = Math.min(x1, x2);
  const top = Math.min(y1, y2);
  const width = Math.abs(x2 - x1);
  const height = Math.abs(y2 - y1);
  current = {
    x: Math.round(left),
    y: Math.round(top),
    width: Math.round(width),
    height: Math.round(height),
  };
  selection.style.display = width > 2 && height > 2 ? "block" : "none";
  selection.style.left = `${left}px`;
  selection.style.top = `${top}px`;
  selection.style.width = `${width}px`;
  selection.style.height = `${height}px`;
  sizeTag.textContent = `${current.width} × ${current.height}`;
}

window.addEventListener("mousedown", (e) => {
  dragging = true;
  startX = e.screenX;
  startY = e.screenY;
  // Use client coords relative to this fullscreen overlay for drawing
  updateSelection(e.clientX, e.clientY, e.clientX, e.clientY);
  (selection as any)._sx = e.clientX;
  (selection as any)._sy = e.clientY;
  (selection as any)._ssx = e.screenX;
  (selection as any)._ssy = e.screenY;
});

window.addEventListener("mousemove", (e) => {
  if (!dragging) return;
  const sx = (selection as any)._sx as number;
  const sy = (selection as any)._sy as number;
  updateSelection(sx, sy, e.clientX, e.clientY);
  // Keep screen-space region
  const ssx = (selection as any)._ssx as number;
  const ssy = (selection as any)._ssy as number;
  const left = Math.min(ssx, e.screenX);
  const top = Math.min(ssy, e.screenY);
  current = {
    x: Math.round(left),
    y: Math.round(top),
    width: Math.round(Math.abs(e.screenX - ssx)),
    height: Math.round(Math.abs(e.screenY - ssy)),
  };
  sizeTag.textContent = `${current.width} × ${current.height}`;
});

window.addEventListener("mouseup", () => {
  dragging = false;
});

async function confirm() {
  if (!current || current.width < 16 || current.height < 16) {
    return;
  }
  await emit("region-selected", current);
  await win.close();
}

async function cancel() {
  await emit("region-cancelled", null);
  await win.close();
}

window.addEventListener("keydown", (e) => {
  if (e.key === "Enter") {
    e.preventDefault();
    void confirm();
  } else if (e.key === "Escape") {
    e.preventDefault();
    void cancel();
  }
});

// Double-click to confirm
window.addEventListener("dblclick", () => {
  void confirm();
});

void once("region-close-request", () => {
  void cancel();
});
