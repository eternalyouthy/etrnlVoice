import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { wireAbout } from "./about";
import { Aurora } from "./aurora";
import { type Place, chooseFolder, wireFolder } from "./folder";

type Info = { uninstall: boolean; update: boolean; startup: boolean; size: number; place: Place };
type Step = "ready" | "working" | "done" | "failed";

const text = {
  close: "Close",
  title: "Speak. The text types itself.",
  sub: "Works in any app and without internet.",
  size: (needed: string) => `Takes about ${needed}`,
  free: (left: string) => ` · ${left} free`,
  startup: "Start with Windows",
  install: "Install",
  update: "Update",
  installing: (percent: number) => `Installing… ${percent}%`,
  installingSub: "Almost no waiting: everything needed is already in this file.",
  installed: "Done. Hold Ctrl + Space and speak.",
  installedSub: "Release the keys, and the text appears where your cursor is.",
  launch: "Launch",
  removeTitle: "Remove sayType?",
  removeSub: "The program and its speech models will be deleted from this computer.",
  removeSettings: "Delete settings too",
  remove: "Remove",
  removing: "Removing…",
  removed: "sayType is removed.",
  removedSub: "Thanks for trying it.",
  failed: "That did not work.",
  retry: "Try again",
  "disk-full": "There is not enough free space on the disk.",
  "bad-path": "There is no such folder or disk.",
  "no-access": "Windows does not allow writing to this folder. Choose another one.",
  "in-use": "Some files are in use. Quit sayType and try again.",
};

document.documentElement.dataset.accent = "solid";

const el = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const title = el("title");
const sub = el("sub");
const option = el("option");
const toggle = el<HTMLInputElement>("toggle");
const place = el("place");
const btnDir = el<HTMLButtonElement>("btn-dir");
const go = el<HTMLButtonElement>("btn-go");
const close = el<HTMLButtonElement>("btn-close");

const info = await invoke<Info>("info");
let step: Step = "ready";
let progress = 0;

const explain = (problem: string) =>
  problem in text ? String(text[problem as keyof typeof text]) : problem;

function show(next: Step, problem = "") {
  step = next;
  option.hidden = next === "working" || next === "done";
  // An update goes where the program already is.
  place.hidden = info.uninstall || next === "working" || next === "done";
  btnDir.hidden = info.update;
  go.hidden = next === "working";
  close.hidden = next === "working";
  if (next === "failed") {
    title.textContent = text.failed;
    sub.textContent = explain(problem);
    go.textContent = text.retry;
  } else if (info.uninstall) {
    title.textContent = { ready: text.removeTitle, working: text.removing, done: text.removed }[next];
    sub.textContent = { ready: text.removeSub, working: "", done: text.removedSub }[next];
    go.textContent = next === "done" ? text.close : text.remove;
  } else {
    const percent = Math.floor(progress * 100);
    title.textContent = { ready: text.title, working: text.installing(percent), done: text.installed }[next];
    sub.textContent = { ready: text.sub, working: text.installingSub, done: text.installedSub }[next];
    go.textContent = next === "done" ? text.launch : info.update ? text.update : text.install;
  }
}

function showPlace({ dir, free }: Place) {
  const size = (bytes: number) =>
    bytes < 1e9 ? `${Math.round(bytes / 1e6)} MB` : `${(bytes / 1e9).toFixed(bytes < 1e11 ? 1 : 0)} GB`;
  el("place-dir").textContent = dir;
  el("place-dir").title = dir;
  el("place-size").textContent = text.size(size(info.size)) + (free === null ? "" : text.free(size(free)));
}

async function run() {
  if (step === "working") return;
  if (step === "done") {
    if (info.uninstall) await getCurrentWindow().close();
    else await invoke("launch").catch((e) => show("failed", String(e)));
    return;
  }
  progress = 0;
  show("working");
  try {
    if (info.uninstall) await invoke("uninstall", { deleteSettings: toggle.checked });
    else await invoke("install", { startup: toggle.checked });
    progress = 1;
    show("done");
    go.focus();
  } catch (e) {
    show("failed", String(e));
  }
}

toggle.checked = info.uninstall ? false : info.startup;
el("option-text").textContent = info.uninstall ? text.removeSettings : text.startup;
close.title = text.close;
close.setAttribute("aria-label", text.close);
close.addEventListener("click", () => void getCurrentWindow().close());
btnDir.addEventListener("click", () => chooseFolder(el("place-dir").textContent ?? ""));
go.addEventListener("click", () => void run());
await listen<number>("progress", (e) => {
  progress = e.payload;
  if (step === "working") show("working");
});
wireAbout();
showPlace(info.place);
wireFolder(showPlace, explain);
show("ready");
go.focus();

// The dot field breathes quietly, and fills from left to right while installing.
const aurora = new Aurora(el<HTMLCanvasElement>("aurora"));
const bands = new Float32Array(12);
const still = window.matchMedia("(prefers-reduced-motion: reduce)");
let last = performance.now();
let filled = 0;

function frame(now: number) {
  const dt = Math.min(0.1, (now - last) / 1000);
  last = now;
  filled += (progress - filled) * Math.min(1, dt * 6);
  for (let i = 0; i < bands.length; i++) {
    const idle = 0.1 + 0.07 * Math.sin(now / 900 + i * 0.8);
    const full = 0.42 + 0.12 * Math.sin(now / 420 + i * 0.9);
    const share = info.uninstall ? 0 : Math.max(0, Math.min(1, filled * bands.length - i));
    bands[i] = idle + (full - idle) * share;
  }
  aurora.draw(bands, dt, () => 232, true, still.matches);
  requestAnimationFrame(frame);
}
requestAnimationFrame(frame);
