import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Aurora } from "./aurora";

type AppState = "idle" | "recording" | "recognizing" | "cleaning" | "inserting";
type CleanupServerStatus = "disabled" | "starting" | "warming_up" | "ready" | "unavailable";
type HotkeyMode = "hold" | "toggle";
type OverlayPosition = "bottom" | "top";
type CleanupCompute = "gpu" | "cpu";
type LanguageSetting = "auto" | "ru" | "en" | "de" | "fr" | "es" | "pl";

type AccentMode = "solid" | "gradient" | "flow";
type OverlayStyle = "wave" | "tape" | "silhouette" | "bars" | "beam";

interface Hotkey {
  mods: number;
  key: number;
}

const DEFAULT_HOTKEY: Hotkey = { mods: 1, key: 0x20 }; // Ctrl + Space

interface UserSettings {
  microphone: string | null;
  language: LanguageSetting;
  cleanup_enabled: boolean;
  cleanup_compute: CleanupCompute;
  hotkey: Hotkey;
  hotkey_mode: HotkeyMode;
  overlay_position: OverlayPosition;
  launch_on_startup: boolean;
  accent_hue: number;
  accent_hue2: number;
  accent_mode: AccentMode;
  overlay_style: OverlayStyle;
}

interface DictationRecord {
  raw: string;
  cleaned: string;
  final_text: string;
  language: string;
  cleanup_applied: boolean;
  cleanup_note: string | null;
  insert_note: string | null;
  audio_ms: number;
  lid_ms: number;
  asr_ms: number;
  cleanup_ms: number;
  insert_ms: number;
}

interface AppSnapshot {
  state: AppState;
  asr_ready: boolean;
  cleanup_status: CleanupServerStatus;
  mic_test_active: boolean;
  notice: string | null;
  settings: UserSettings;
  hotkey_keys: string[];
  hotkey_choice: { keys: string[]; refused: boolean } | null;
  microphones: string[];
  default_microphone: string | null;
  last_dictation: DictationRecord | null;
  asr_threads: number;
  models_found: boolean;
  llama_found: boolean;
}

interface LevelsPayload {
  bands: number[];
  rms: number;
}

const BAND_COUNT = 9;
// Travel of each bar in px, edge to center; the design mirrors these 12 into 24 bars.
const WAVE_TRAVEL = [10, 14, 18, 21, 24, 26, 29, 30, 32, 33, 34, 34];
const WAVE_BAR_COUNT = WAVE_TRAVEL.length * 2;
const WAVE_BAR_REST = 4;

let currentSnapshot: AppSnapshot | null = null;
let transcriptView: "cleaned" | "raw" = "cleaned";
let showingSettings = false;
let draggingHue = false;
let copyResetTimer: number | null = null;

// Voice-reactive animation state (time-based attack/release in rAF)
const targetBands = new Float32Array(BAND_COUNT);
const smoothedBands = new Float32Array(BAND_COUNT);
let rafId: number | null = null;
let lastFrameTs = 0;
const reducedMotionQuery = window.matchMedia("(prefers-reduced-motion: reduce)");

const el = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;

const aurora = new Aurora(el<HTMLCanvasElement>("aurora"));
const statusText = el<HTMLSpanElement>("status-text");
const btnViewToggle = el<HTMLButtonElement>("btn-view-toggle");
const settingsPanel = el<HTMLElement>("settings");
const accentHue = el<HTMLInputElement>("accent-hue");
const accentHue2 = el<HTMLInputElement>("accent-hue2");
const segAccent = el<HTMLDivElement>("seg-accent");
const segStyle = el<HTMLDivElement>("seg-style");
const transcriptBody = el<HTMLDivElement>("transcript-body");
const transcriptMeta = el<HTMLDivElement>("transcript-meta");
const transcriptNote = el<HTMLDivElement>("transcript-note");
const selectMic = el<HTMLSelectElement>("select-mic");
const btnRefreshMics = el<HTMLButtonElement>("btn-refresh-mics");
const cleanupSub = el<HTMLSpanElement>("cleanup-sub");
const segLang = el<HTMLDivElement>("seg-lang");
const segCompute = el<HTMLDivElement>("seg-compute");
const segHotkey = el<HTMLDivElement>("seg-hotkey");
const segPill = el<HTMLDivElement>("seg-pill");
const toggleCleanup = el<HTMLInputElement>("toggle-cleanup");
const toggleStartup = el<HTMLInputElement>("toggle-startup");
const keycaps = el<HTMLDivElement>("keycaps");
const btnHotkey = el<HTMLButtonElement>("btn-hotkey");
const btnHotkeyReset = el<HTMLButtonElement>("btn-hotkey-reset");
const hotkeyChoice = el<HTMLDivElement>("hotkey-choice");
const hotkeyChoiceKeys = el<HTMLDivElement>("hotkey-choice-keys");
const hotkeyChoiceHint = el<HTMLSpanElement>("hotkey-choice-hint");
const hotkeyHint = el<HTMLSpanElement>("hotkey-hint");
const bottomWaveform = el<HTMLDivElement>("bottom-waveform");
const btnMicTest = el<HTMLButtonElement>("btn-mic-test");
const viewToggle = el<HTMLDivElement>("view-toggle");
const btnCopy = el<HTMLButtonElement>("btn-copy");
const about = el<HTMLDialogElement>("about");

const waveBars: HTMLDivElement[] = [];
for (let i = 0; i < WAVE_BAR_COUNT; i++) {
  const bar = document.createElement("div");
  bar.className = "wave-bar";
  bottomWaveform.appendChild(bar);
  waveBars.push(bar);
}

function isAudioActive(snap: AppSnapshot | null): boolean {
  if (!snap) return false;
  return snap.state === "recording" || snap.mic_test_active;
}

function sampleMirroredBand(d: number): number {
  const pos = d * (BAND_COUNT - 1);
  const lo = Math.floor(pos);
  const hi = Math.min(BAND_COUNT - 1, lo + 1);
  const frac = pos - lo;
  return smoothedBands[lo] * (1 - frac) + smoothedBands[hi] * frac;
}

function renderWaveAndGlow(dt = 0) {
  // Reduced motion: a steady glow while listening instead of a pulsing one.
  const steady = reducedMotionQuery.matches ? (isAudioActive(currentSnapshot) ? 0.35 : 0) : null;
  aurora.draw(steady === null ? smoothedBands : new Float32Array(BAND_COUNT).fill(steady), steady === null ? dt : 0, hueAt);

  const half = (WAVE_BAR_COUNT - 1) / 2;
  for (let i = 0; i < WAVE_BAR_COUNT; i++) {
    const level = sampleMirroredBand(Math.abs(i - half) / half);
    const travel = WAVE_TRAVEL[Math.min(i, WAVE_BAR_COUNT - 1 - i)];
    waveBars[i].style.height = `${(WAVE_BAR_REST + level * travel).toFixed(1)}px`;
    waveBars[i].style.setProperty("--h", hueAt(i / (WAVE_BAR_COUNT - 1), level).toFixed(1));
  }
}

function tickAnimation(now: number) {
  if (lastFrameTs === 0) lastFrameTs = now;
  const dt = Math.min(0.05, Math.max(0.001, (now - lastFrameTs) / 1000));
  lastFrameTs = now;

  const active = isAudioActive(currentSnapshot);
  const kAttack = 1 - Math.exp(-21 * dt);
  const kRelease = 1 - Math.exp(-6 * dt);

  let maxVal = 0;
  for (let i = 0; i < BAND_COUNT; i++) {
    const target = active ? targetBands[i] : 0;
    const cur = smoothedBands[i];
    const k = target > cur ? kAttack : kRelease;
    const next = cur + (target - cur) * k;
    smoothedBands[i] = next < 0.0005 && !active ? 0 : next;
    if (smoothedBands[i] > maxVal) maxVal = smoothedBands[i];
  }

  renderWaveAndGlow(dt);

  if (active || maxVal > 0.002) {
    rafId = window.requestAnimationFrame(tickAnimation);
  } else {
    rafId = null;
    lastFrameTs = 0;
    targetBands.fill(0);
    smoothedBands.fill(0);
    renderWaveAndGlow();
  }
}

function ensureAnimationLoop() {
  if (rafId === null) {
    lastFrameTs = 0;
    rafId = window.requestAnimationFrame(tickAnimation);
  }
}

function setSegActive(container: HTMLElement, value: string) {
  container.querySelectorAll("button").forEach((btn) => {
    const isActive = btn.dataset.val === value;
    btn.classList.toggle("active", isActive);
    btn.setAttribute("aria-pressed", isActive ? "true" : "false");
  });
}

function showSettings(show: boolean) {
  showingSettings = show;
  if (!show) stopChoosingHotkey();
  settingsPanel.classList.toggle("is-open", show);
  settingsPanel.inert = !show;
  btnViewToggle.textContent = show ? "Done" : "Settings";
  btnViewToggle.setAttribute("aria-pressed", show ? "true" : "false");
}

const DEFAULT_HUE = 232;

/** Relative luminance (WCAG) of an HSL color. */
function luminance(h: number, s: number, l: number): number {
  const a = s * Math.min(l, 1 - l);
  const channel = (n: number) => {
    const k = (n + h / 30) % 12;
    const c = l - a * Math.max(-1, Math.min(k - 3, 9 - k, 1));
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * channel(0) + 0.7152 * channel(8) + 0.0722 * channel(4);
}

// The accent runs from one chosen hue to the other, along the strip, and back.
const accent = { hue: DEFAULT_HUE, hue2: 287, mode: "solid" as AccentMode };
const ACCENT_STEP_MS = 120;
let accentTimer: number | null = null;
let accentTickAt = 0;
let shimmer = 0;
let flowPos = 0;

/** Hue at `u` (0-1, left to right); a louder voice pushes the colors along. */
function hueAt(u: number, voice = 0): number {
  if (accent.mode === "solid") return accent.hue;
  const pos =
    accent.mode === "flow" ? u * 0.6 + flowPos : u + 0.18 * Math.sin((shimmer / 14) * Math.PI);
  const folded = Math.abs((pos + voice * 0.25) % 2);
  const share = folded > 1 ? 2 - folded : folded;
  return accent.hue + (accent.hue2 - accent.hue) * share;
}

function paintAccent() {
  const style = document.documentElement.style;
  const hues = [0, 0.5, 1].map((u) => hueAt(u));
  const [left, middle, right] = hues;
  const near = (h: number) => Math.max(middle - 40, Math.min(middle + 40, h));
  style.setProperty("--h-left", left.toFixed(1));
  style.setProperty("--h-mid", middle.toFixed(1));
  style.setProperty("--h-right", right.toFixed(1));
  // Small controls show a narrower slice, so their text stays readable on a rainbow.
  style.setProperty("--h-from", near(left).toFixed(1));
  style.setProperty("--h-to", near(right).toFixed(1));
  // Text on the accent: dark on yellow, green and cyan. A gradient is judged by its middle.
  style.setProperty("--on-accent", luminance(middle, 1, 0.6) > 0.36 ? "#0A0A0A" : "#FFFFFF");
  // The same colors are too bright to be readable on white.
  let ink = 0.56;
  const brightest = () => Math.max(...hues.map((h) => luminance(h, 0.92, ink)));
  while (ink > 0.2 && 1.05 / (brightest() + 0.05) < 4) ink -= 0.02;
  style.setProperty("--ink-l", `${Math.round(ink * 100)}%`);
  if (rafId === null) renderWaveAndGlow();
}

// A timer with a few steps a second: a CSS animation would redraw the window at 60 fps all day.
function tickAccent() {
  const now = performance.now();
  const dt = Math.min(0.5, (now - accentTickAt) / 1000);
  accentTickAt = now;
  if (document.hidden) return;
  shimmer += dt;
  // One way takes 5 s, or longer for a wide range so the colors never rush.
  flowPos = (flowPos + dt / Math.max(5, Math.abs(accent.hue2 - accent.hue) / 30)) % 2;
  paintAccent();
}

function applyAccent(hue: number, hue2: number, mode: AccentMode) {
  Object.assign(accent, { hue, hue2, mode });
  document.documentElement.dataset.accent = mode;
  accentHue.style.setProperty("--thumb", String(hue));
  accentHue2.style.setProperty("--thumb", String(hue2));
  accentHue2.inert = mode === "solid";

  const moving = mode !== "solid" && !reducedMotionQuery.matches;
  if (moving && accentTimer === null) {
    accentTickAt = performance.now();
    accentTimer = window.setInterval(tickAccent, ACCENT_STEP_MS);
  } else if (!moving && accentTimer !== null) {
    window.clearInterval(accentTimer);
    accentTimer = null;
  }
  paintAccent();
}

function renderStatus(snap: AppSnapshot) {
  let label = "Ready";

  if (!snap.models_found) {
    label = "No models";
  } else if (snap.state === "recording") {
    label = "Listening";
  } else if (snap.mic_test_active) {
    label = "Testing mic";
  } else if (snap.state === "recognizing") {
    label = "Transcribing";
  } else if (snap.state === "cleaning") {
    label = "Cleaning";
  } else if (snap.state === "inserting") {
    label = "Pasting";
  } else if (!snap.asr_ready) {
    label = snap.notice ? "ASR error" : "Loading ASR";
  } else if (snap.settings.cleanup_enabled && snap.cleanup_status === "warming_up") {
    label = "Warming GPU";
  } else if (snap.settings.cleanup_enabled && snap.cleanup_status === "starting") {
    label = "Starting LLM";
  } else if (!snap.settings.cleanup_enabled) {
    label = "Raw mode";
  }

  statusText.textContent = label;

  let sub = "";
  if (!snap.settings.cleanup_enabled) {
    sub = "Off · 0 MB LLM memory";
  } else if (snap.cleanup_status === "unavailable") {
    sub = "Unavailable · raw fallback";
  } else if (snap.cleanup_status === "warming_up") {
    sub = "Warming up shaders…";
  } else if (snap.cleanup_status === "starting") {
    sub = "Starting local server…";
  }

  if (sub) {
    cleanupSub.textContent = sub;
    cleanupSub.classList.remove("hidden");
  } else {
    cleanupSub.textContent = "";
    cleanupSub.classList.add("hidden");
  }
}

function renderMicList(snap: AppSnapshot) {
  const chosen = snap.settings.microphone;
  const missing = chosen !== null && !snap.microphones.includes(chosen);
  const signature = `${snap.default_microphone ?? ""}|${snap.microphones.join("|")}|${missing ? chosen : ""}`;
  if (selectMic.dataset.sig !== signature) {
    selectMic.dataset.sig = signature;
    selectMic.innerHTML = "";

    const defOpt = document.createElement("option");
    defOpt.value = "";
    defOpt.textContent = snap.default_microphone
      ? `Default (${snap.default_microphone})`
      : "System Default";
    selectMic.appendChild(defOpt);

    for (const mic of snap.microphones) {
      const opt = document.createElement("option");
      opt.value = mic;
      opt.textContent = mic;
      selectMic.appendChild(opt);
    }
    if (missing) {
      const opt = document.createElement("option");
      opt.value = chosen;
      opt.textContent = `${chosen} (not connected)`;
      selectMic.appendChild(opt);
    }
  }
  selectMic.value = chosen ?? "";
}

function renderTranscriptToggle(snap: AppSnapshot) {
  const rec = snap.last_dictation;
  const hasDiff =
    rec !== null &&
    rec.cleanup_applied &&
    rec.raw.trim() !== rec.cleaned.trim();

  viewToggle.classList.toggle("hidden", !hasDiff);
  if (hasDiff) {
    viewToggle.querySelectorAll("button").forEach((b) => {
      const active = b.dataset.view === transcriptView;
      b.classList.toggle("active", active);
      b.setAttribute("aria-pressed", active ? "true" : "false");
    });
  }
}

function renderNotes(notes: (string | null)[]) {
  const text = notes.filter(Boolean).join(" · ");
  transcriptNote.textContent = text;
  transcriptNote.classList.toggle("hidden", !text);
}

function renderTranscript(snap: AppSnapshot) {
  const rec = snap.last_dictation;
  if (!rec) {
    btnCopy.disabled = true;
    transcriptBody.className = "transcript-body is-empty";
    transcriptBody.textContent =
      snap.settings.hotkey_mode === "hold"
        ? `Hold ${hotkeyText(snap)} anywhere to dictate…`
        : `Press ${hotkeyText(snap)} anywhere to start dictating…`;
    transcriptMeta.classList.add("hidden");
    transcriptMeta.textContent = "";
    renderNotes([snap.notice]);
    renderTranscriptToggle(snap);
    return;
  }

  btnCopy.disabled = false;
  const hasDiff = rec.cleanup_applied && rec.raw.trim() !== rec.cleaned.trim();
  if (!hasDiff) {
    transcriptView = "cleaned";
  }

  const display = transcriptView === "raw" ? rec.raw : rec.final_text;
  const len = display.length;
  let sizeCls = "";
  if (len > 210) {
    sizeCls = "is-long";
  } else if (len > 85) {
    sizeCls = "is-medium";
  }
  transcriptBody.className = sizeCls ? `transcript-body ${sizeCls}` : "transcript-body";
  transcriptBody.textContent = display;

  const parts: string[] = [rec.language.toUpperCase()];
  if (rec.lid_ms > 0) parts.push(`LID ${rec.lid_ms}ms`);
  parts.push(`ASR ${rec.asr_ms}ms`);
  if (rec.cleanup_ms > 0) parts.push(`LLM ${rec.cleanup_ms}ms`);
  transcriptMeta.textContent = parts.join(" · ");
  transcriptMeta.classList.remove("hidden");

  // A notice is newer than the phrase still on screen.
  renderNotes(snap.notice ? [snap.notice] : [rec.insert_note, rec.cleanup_note]);
  renderTranscriptToggle(snap);
}

function render(snap: AppSnapshot) {
  currentSnapshot = snap;
  renderStatus(snap);
  renderMicList(snap);
  renderTranscript(snap);

  const isRec = snap.state === "recording";
  const audioLive = isAudioActive(snap);

  renderKeys(keycaps, snap.hotkey_keys);
  renderHotkeyChoice(snap);
  keycaps.classList.toggle("is-recording", isRec);
  hotkeyHint.textContent =
    snap.settings.hotkey_mode === "hold"
      ? "Hold while speaking · Esc cancels"
      : "Press to start and stop · Esc cancels";
  hotkeyHint.classList.toggle("hidden", audioLive);
  bottomWaveform.classList.toggle("hidden", !audioLive);

  btnMicTest.classList.toggle("is-active", snap.mic_test_active);
  btnMicTest.textContent = snap.mic_test_active ? "Stop test" : "Test mic";
  btnMicTest.setAttribute("aria-pressed", snap.mic_test_active ? "true" : "false");

  // Once audio stops, a running loop lets the glow decay and then ends itself.
  if (audioLive) ensureAnimationLoop();
  else targetBands.fill(0);

  setSegActive(segLang, snap.settings.language);
  setSegActive(segCompute, snap.settings.cleanup_compute);
  setSegActive(segHotkey, snap.settings.hotkey_mode);
  setSegActive(segPill, snap.settings.overlay_position);
  setSegActive(segStyle, snap.settings.overlay_style);

  toggleCleanup.checked = snap.settings.cleanup_enabled;
  toggleStartup.checked = snap.settings.launch_on_startup;
  if (!draggingHue) {
    const { accent_hue, accent_hue2, accent_mode } = snap.settings;
    accentHue.value = String(accent_hue);
    accentHue2.value = String(accent_hue2);
    applyAccent(accent_hue, accent_hue2, accent_mode);
    setSegActive(segAccent, accent_mode);
  }
  segCompute.classList.toggle("is-disabled", !snap.settings.cleanup_enabled);
  segCompute.inert = !snap.settings.cleanup_enabled;
}

const hotkeyText = (snap: AppSnapshot) => snap.hotkey_keys.join(" + ");

/** Keycaps already on screen stay in place, so only a newly pressed key animates in. */
function renderKeys(container: HTMLElement, keys: string[]) {
  const shown = Array.from(container.children) as HTMLElement[];
  let same = 0;
  while (same < keys.length && shown[same]?.textContent === keys[same]) same++;
  shown.slice(same).forEach((cap) => cap.remove());
  for (const key of keys.slice(same)) {
    const cap = document.createElement("kbd");
    cap.textContent = key;
    container.appendChild(cap);
  }
}

// The keyboard belongs to the engine while a hotkey is being chosen; it reports each key here.
const CHOICE_TIMEOUT_MS = 14_000;
let choiceTimer: number | null = null;
let choosingHotkey = false;

function stopChoosingHotkey() {
  if (choosingHotkey) invoke("choose_hotkey", { active: false }).catch(console.error);
}

function hideHotkeyChoice(delay: number) {
  if (choiceTimer !== null) window.clearTimeout(choiceTimer);
  choiceTimer = window.setTimeout(() => hotkeyChoice.classList.remove("is-open", "is-saved"), delay);
}

function renderHotkeyChoice(snap: AppSnapshot) {
  const { mods, key } = snap.settings.hotkey;
  btnHotkeyReset.classList.toggle(
    "hidden",
    mods === DEFAULT_HOTKEY.mods && key === DEFAULT_HOTKEY.key,
  );

  const choice = snap.hotkey_choice;
  if (choice) {
    if (!choosingHotkey) hotkeyChoiceKeys.replaceChildren();
    choosingHotkey = true;
    hotkeyChoice.classList.remove("is-saved");
    hotkeyChoice.classList.add("is-open");
    renderKeys(hotkeyChoiceKeys, choice.keys);
    hotkeyChoiceHint.textContent = choice.refused
      ? "This one can't be used. Try Ctrl, Alt or Win with a key"
      : "Esc cancels";
    if (choiceTimer !== null) window.clearTimeout(choiceTimer);
    choiceTimer = window.setTimeout(stopChoosingHotkey, CHOICE_TIMEOUT_MS);
    return;
  }
  if (!choosingHotkey) return;
  choosingHotkey = false;

  const pressed = Array.from(hotkeyChoiceKeys.children, (cap) => cap.textContent).join(" + ");
  if (pressed !== hotkeyText(snap)) {
    hideHotkeyChoice(0);
    return;
  }
  // Ctrl with a letter usually does something in other apps, and now it no longer will.
  const taken = mods === 1 && key >= 0x41 && key <= 0x5a;
  hotkeyChoice.classList.add("is-saved");
  hotkeyChoiceHint.textContent = taken
    ? `Saved. Other apps no longer get ${hotkeyText(snap)}`
    : "Saved";
  hideHotkeyChoice(taken ? 2400 : 1100);
}

let lastPatch: Promise<void> = Promise.resolve();

/** One change at a time: each is made to the settings the previous one left. */
function patchSettings(partial: Partial<UserSettings>) {
  lastPatch = lastPatch.then(async () => {
    if (!currentSnapshot) return;
    const next: UserSettings = { ...currentSnapshot.settings, ...partial };
    try {
      render(await invoke<AppSnapshot>("update_settings", { settings: next }));
    } catch (err) {
      console.error("Failed updating settings:", err);
      // Puts the control back to what is really set.
      render(currentSnapshot);
    }
  });
}

function wireSeg<T extends string>(container: HTMLElement, onChange: (val: T) => void) {
  container.querySelectorAll("button").forEach((btn) => {
    btn.addEventListener("click", () => {
      const val = btn.dataset.val as T | undefined;
      if (val) onChange(val);
    });
  });
}

/** A control clicked with the mouse must not keep the keyboard: the next key press, such as the
 *  space of the dictation hotkey, would press it again or pick another microphone. */
function releaseKeyboardAfterMouse() {
  let byMouse = false;
  document.addEventListener("pointerdown", () => (byMouse = true), true);
  document.addEventListener("keydown", () => (byMouse = false), true);
  const release = () => {
    const active = document.activeElement;
    if (byMouse && (active instanceof HTMLButtonElement || active instanceof HTMLInputElement)) active.blur();
  };
  document.addEventListener("click", release);
  // The list stays focused while it is open, so letters and space are ignored there instead.
  selectMic.addEventListener("keydown", (ev) => {
    if (ev.key.length === 1) ev.preventDefault();
  });
  selectMic.addEventListener("change", () => {
    if (byMouse) selectMic.blur();
  });
}

async function init() {
  releaseKeyboardAfterMouse();
  const win = getCurrentWindow();

  el("btn-minimize").addEventListener("click", () => {
    win.minimize().catch(console.error);
  });
  el("btn-close").addEventListener("click", () => {
    win.close().catch(console.error);
  });

  btnViewToggle.addEventListener("click", () => showSettings(!showingSettings));
  // A press outside the panel, or Esc, closes it. The bottom row stays usable next to it.
  document.addEventListener("pointerdown", (ev) => {
    const t = ev.target as Element;
    if (showingSettings && t.closest("#view-main")) showSettings(false);
  });
  document.addEventListener("keydown", (ev) => {
    if (ev.key === "Escape" && showingSettings && !about.open) showSettings(false);
  });

  // Colors follow the drag at once; the choice is saved when it ends.
  for (const strip of [accentHue, accentHue2]) {
    strip.addEventListener("input", () => {
      draggingHue = true;
      if (Math.abs(strip.valueAsNumber - DEFAULT_HUE) <= 7) strip.value = String(DEFAULT_HUE);
      applyAccent(accentHue.valueAsNumber, accentHue2.valueAsNumber, accent.mode);
    });
    strip.addEventListener("change", () => {
      draggingHue = false;
      patchSettings({
        accent_hue: accentHue.valueAsNumber,
        accent_hue2: accentHue2.valueAsNumber,
      });
    });
    // There is no change event when the drag ends where it began.
    for (const end of ["pointerup", "pointercancel", "keyup", "blur"]) {
      strip.addEventListener(end, () => (draggingHue = false));
    }
  }
  wireSeg<AccentMode>(segAccent, (val) => patchSettings({ accent_mode: val }));
  wireSeg<OverlayStyle>(segStyle, (val) => patchSettings({ overlay_style: val }));

  el("btn-about").addEventListener("click", () => about.showModal());
  el("btn-about-close").addEventListener("click", () => about.close());
  // The card fills the dialog, so only a press on the backdrop hits the dialog element itself.
  about.addEventListener("pointerdown", (ev) => {
    if (ev.target === about) about.close();
  });
  about.querySelectorAll<HTMLButtonElement>("[data-link]").forEach((btn) => {
    btn.addEventListener("click", () => {
      invoke("open_link", { link: btn.dataset.link }).catch(console.error);
    });
  });
  getVersion()
    .then((v) => (el("about-version").textContent = `Version ${v}`))
    .catch(console.error);

  btnMicTest.addEventListener("click", async () => {
    if (!currentSnapshot) return;
    try {
      const snap = await invoke<AppSnapshot>("set_mic_test", {
        active: !currentSnapshot.mic_test_active,
      });
      render(snap);
    } catch (err) {
      console.error("Mic test failed:", err);
    }
  });

  btnRefreshMics.addEventListener("click", async () => {
    const snap = await invoke<AppSnapshot>("refresh_microphones");
    render(snap);
  });

  selectMic.addEventListener("change", () => {
    const val = selectMic.value.trim();
    patchSettings({ microphone: val ? val : null });
  });

  wireSeg<LanguageSetting>(segLang, (val) => patchSettings({ language: val }));
  wireSeg<CleanupCompute>(segCompute, (val) => patchSettings({ cleanup_compute: val }));
  wireSeg<HotkeyMode>(segHotkey, (val) => patchSettings({ hotkey_mode: val }));
  btnHotkey.addEventListener("click", () => {
    btnHotkey.blur();
    invoke("choose_hotkey", { active: true }).catch(console.error);
  });
  btnHotkeyReset.addEventListener("click", () => patchSettings({ hotkey: DEFAULT_HOTKEY }));
  hotkeyChoice.addEventListener("click", stopChoosingHotkey);
  window.addEventListener("blur", stopChoosingHotkey);

  wireSeg<OverlayPosition>(segPill, (val) => patchSettings({ overlay_position: val }));

  toggleCleanup.addEventListener("change", () => {
    patchSettings({ cleanup_enabled: toggleCleanup.checked });
  });
  toggleStartup.addEventListener("change", () => {
    patchSettings({ launch_on_startup: toggleStartup.checked });
  });

  viewToggle.querySelectorAll("button").forEach((btn) => {
    btn.addEventListener("click", () => {
      const v = btn.dataset.view as "cleaned" | "raw" | undefined;
      if (!v || !currentSnapshot) return;
      transcriptView = v;
      renderTranscript(currentSnapshot);
    });
  });

  const copyPhrase = async () => {
    const rec = currentSnapshot?.last_dictation;
    if (!rec) return;
    const text = transcriptView === "raw" ? rec.raw : rec.final_text;
    try {
      btnCopy.textContent = (await invoke<boolean>("copy_text", { text })) ? "Copied" : "Not copied";
      if (copyResetTimer !== null) window.clearTimeout(copyResetTimer);
      copyResetTimer = window.setTimeout(() => {
        btnCopy.textContent = "Copy";
      }, 1300);
    } catch (err) {
      console.error("Copy failed:", err);
    }
  };
  btnCopy.addEventListener("click", copyPhrase);

  // Ctrl+C anywhere copies the last phrase. By key position, so it works in the Russian layout too.
  document.addEventListener("keydown", (ev) => {
    const isCopy = ev.code === "KeyC" && ev.ctrlKey && !ev.shiftKey && !ev.altKey;
    if (!isCopy || ev.repeat || about.open || window.getSelection()?.toString()) return;
    ev.preventDefault();
    void copyPhrase();
  });

  await listen<AppSnapshot>("engine-snapshot", (ev) => render(ev.payload));
  await listen<LevelsPayload>("mic-levels", (ev) => {
    const bands = ev.payload.bands;
    for (let i = 0; i < BAND_COUNT; i++) {
      targetBands[i] = Math.max(0, Math.min(1, bands[i] ?? 0));
    }
    if (isAudioActive(currentSnapshot)) {
      ensureAnimationLoop();
    }
  });

  const initial = await invoke<AppSnapshot>("get_snapshot");
  render(initial);
}

init().catch(console.error);
