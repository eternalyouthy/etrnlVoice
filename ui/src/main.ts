import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";

type AppState = "idle" | "recording" | "recognizing" | "cleaning" | "inserting";
type CleanupServerStatus = "disabled" | "starting" | "warming_up" | "ready" | "unavailable";
type HotkeyMode = "hold" | "toggle";
type OverlayPosition = "bottom" | "top";
type CleanupCompute = "gpu" | "cpu";
type LanguageSetting = "auto" | "ru" | "en" | "uk";

interface UserSettings {
  microphone: string | null;
  language: LanguageSetting;
  cleanup_enabled: boolean;
  cleanup_compute: CleanupCompute;
  hotkey_mode: HotkeyMode;
  overlay_position: OverlayPosition;
  launch_on_startup: boolean;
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

const METER_BAR_COUNT = 17;
let currentSnapshot: AppSnapshot | null = null;
let transcriptView: "cleaned" | "raw" = "cleaned";
let copyResetTimer: number | null = null;

const el = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;

const statusPill = el<HTMLSpanElement>("status-pill");
const statusText = el<HTMLSpanElement>("status-text");
const computeChip = el<HTMLSpanElement>("compute-chip");
const computeChipText = el<HTMLSpanElement>("compute-chip-text");
const hotkeyHint = el<HTMLSpanElement>("hotkey-hint");
const btnMicTest = el<HTMLButtonElement>("btn-mic-test");
const micTestLabel = el<HTMLSpanElement>("mic-test-label");
const meterWrap = document.querySelector(".meter-wrap") as HTMLDivElement;
const meterBarsEl = el<HTMLDivElement>("meter-bars");
const selectMic = el<HTMLSelectElement>("select-mic");
const btnRefreshMics = el<HTMLButtonElement>("btn-refresh-mics");
const ukNote = el<HTMLSpanElement>("uk-note");
const cleanupSub = el<HTMLSpanElement>("cleanup-sub");
const segLang = el<HTMLDivElement>("seg-lang");
const segCompute = el<HTMLDivElement>("seg-compute");
const segHotkey = el<HTMLDivElement>("seg-hotkey");
const segPill = el<HTMLDivElement>("seg-pill");
const toggleCleanup = el<HTMLInputElement>("toggle-cleanup");
const toggleStartup = el<HTMLInputElement>("toggle-startup");
const langBadge = el<HTMLSpanElement>("lang-badge");
const viewToggle = el<HTMLDivElement>("view-toggle");
const btnCopy = el<HTMLButtonElement>("btn-copy");
const copyLabel = el<HTMLSpanElement>("copy-label");
const transcriptBody = el<HTMLDivElement>("transcript-body");
const transcriptNote = el<HTMLDivElement>("transcript-note");
const timingTag = el<HTMLSpanElement>("timing-tag");

const meterBars: HTMLDivElement[] = [];
for (let i = 0; i < METER_BAR_COUNT; i++) {
  const b = document.createElement("div");
  b.className = "meter-bar";
  meterBarsEl.appendChild(b);
  meterBars.push(b);
}

function updateMeter(bands: number[]) {
  for (let i = 0; i < METER_BAR_COUNT; i++) {
    // Mirror the 9 audio bands symmetrically across 17 bars for a balanced waveform.
    const dist = Math.abs(i - (METER_BAR_COUNT - 1) / 2);
    const bandIdx = Math.min(8, Math.round(dist));
    const amp = Math.max(0, Math.min(1, bands[bandIdx] ?? 0));
    const px = 4 + amp * 20;
    meterBars[i].style.height = `${px.toFixed(1)}px`;
  }
}

function setSegActive(container: HTMLElement, value: string) {
  container.querySelectorAll("button").forEach((btn) => {
    btn.classList.toggle("active", btn.dataset.val === value);
  });
}

function renderStatus(snap: AppSnapshot) {
  let label = "Ready";
  let cls = "is-ready";

  if (!snap.models_found) {
    label = "No models";
    cls = "is-loading";
  } else if (snap.state === "recording") {
    label = "Recording";
    cls = "is-recording";
  } else if (snap.state === "recognizing") {
    label = "Transcribing";
    cls = "is-processing";
  } else if (snap.state === "cleaning") {
    label = "Cleaning";
    cls = "is-processing";
  } else if (snap.state === "inserting") {
    label = "Pasting";
    cls = "is-processing";
  } else if (!snap.asr_ready) {
    label = "Loading ASR";
    cls = "is-loading";
  } else if (snap.settings.cleanup_enabled && snap.cleanup_status === "warming_up") {
    label = "Warming GPU";
    cls = "is-loading";
  } else if (snap.settings.cleanup_enabled && snap.cleanup_status === "starting") {
    label = "Starting LLM";
    cls = "is-loading";
  } else if (!snap.settings.cleanup_enabled) {
    label = "Raw mode";
    cls = "is-off";
  }

  statusPill.className = `status-pill ${cls}`;
  statusText.textContent = label;

  computeChip.className = "compute-chip";
  if (!snap.settings.cleanup_enabled) {
    computeChipText.textContent = "Cleanup off";
  } else if (snap.cleanup_status === "unavailable") {
    computeChipText.textContent = "LLM offline";
  } else if (snap.cleanup_status === "starting" || snap.cleanup_status === "warming_up") {
    computeChip.classList.add("is-warming");
    computeChipText.textContent =
      snap.settings.cleanup_compute === "gpu" ? "GPU · Starting" : "CPU · Starting";
  } else {
    computeChip.classList.add("is-on");
    computeChipText.textContent =
      snap.settings.cleanup_compute === "gpu" ? "GPU · Vulkan" : "CPU";
  }

  if (snap.settings.cleanup_enabled) {
    if (snap.cleanup_status === "unavailable") {
      cleanupSub.textContent = "Unavailable · raw fallback";
    } else if (snap.cleanup_status === "warming_up") {
      cleanupSub.textContent = "Warming up shaders…";
    } else if (snap.cleanup_status === "starting") {
      cleanupSub.textContent = "Starting local server…";
    } else {
      cleanupSub.textContent = "Spokenly · Local LLM";
    }
  } else {
    cleanupSub.textContent = "Off · 0 MB LLM memory";
  }
}

function renderMicList(snap: AppSnapshot) {
  const signature = `${snap.default_microphone ?? ""}|${snap.microphones.join("|")}`;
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
  }
  selectMic.value = snap.settings.microphone ?? "";
}

function renderTranscript(snap: AppSnapshot) {
  const rec = snap.last_dictation;
  if (!rec) {
    langBadge.classList.add("hidden");
    viewToggle.classList.add("hidden");
    transcriptNote.classList.add("hidden");
    btnCopy.disabled = true;
    transcriptBody.classList.add("is-empty");
    transcriptBody.textContent =
      snap.settings.hotkey_mode === "hold"
        ? "Hold Ctrl + Space anywhere to dictate…"
        : "Press Ctrl + Space anywhere to start dictating…";
    timingTag.textContent = "";
    return;
  }

  langBadge.classList.remove("hidden");
  langBadge.textContent = rec.language.toUpperCase();
  btnCopy.disabled = false;

  const hasDiff = rec.cleanup_applied && rec.raw.trim() !== rec.cleaned.trim();
  if (hasDiff) {
    viewToggle.classList.remove("hidden");
    viewToggle.querySelectorAll("button").forEach((b) => {
      b.classList.toggle("active", b.dataset.view === transcriptView);
    });
  } else {
    viewToggle.classList.add("hidden");
    transcriptView = "cleaned";
  }

  transcriptBody.classList.remove("is-empty");
  transcriptBody.textContent = transcriptView === "raw" ? rec.raw : rec.final_text;

  const note = rec.insert_note ?? rec.cleanup_note;
  if (note) {
    transcriptNote.textContent = note;
    transcriptNote.classList.remove("hidden");
  } else {
    transcriptNote.classList.add("hidden");
  }

  const parts: string[] = [];
  if (rec.lid_ms > 0) parts.push(`LID ${rec.lid_ms}ms`);
  parts.push(`ASR ${rec.asr_ms}ms`);
  if (rec.cleanup_ms > 0) parts.push(`LLM ${rec.cleanup_ms}ms`);
  timingTag.textContent = parts.join(" · ");
}

function render(snap: AppSnapshot) {
  currentSnapshot = snap;
  renderStatus(snap);
  renderMicList(snap);
  renderTranscript(snap);

  hotkeyHint.textContent =
    snap.settings.hotkey_mode === "hold"
      ? "Hold while speaking · Esc cancels"
      : "Press to toggle · Esc cancels";

  btnMicTest.classList.toggle("is-active", snap.mic_test_active);
  micTestLabel.textContent = snap.mic_test_active ? "Stop test" : "Test mic";

  const isRec = snap.state === "recording";
  meterWrap.classList.toggle("is-live", snap.mic_test_active);
  meterWrap.classList.toggle("is-recording", isRec);
  if (!snap.mic_test_active && !isRec) {
    updateMeter([]);
  }

  setSegActive(segLang, snap.settings.language);
  setSegActive(segCompute, snap.settings.cleanup_compute);
  setSegActive(segHotkey, snap.settings.hotkey_mode);
  setSegActive(segPill, snap.settings.overlay_position);

  toggleCleanup.checked = snap.settings.cleanup_enabled;
  toggleStartup.checked = snap.settings.launch_on_startup;
  segCompute.classList.toggle("is-disabled", !snap.settings.cleanup_enabled);
  ukNote.classList.toggle("hidden", snap.settings.language !== "uk");
}

async function patchSettings(partial: Partial<UserSettings>) {
  if (!currentSnapshot) return;
  const next: UserSettings = { ...currentSnapshot.settings, ...partial };
  try {
    const snap = await invoke<AppSnapshot>("update_settings", { settings: next });
    render(snap);
  } catch (err) {
    console.error("Failed updating settings:", err);
  }
}

function wireSeg<T extends string>(container: HTMLElement, onChange: (val: T) => void) {
  container.querySelectorAll("button").forEach((btn) => {
    btn.addEventListener("click", () => {
      const val = btn.dataset.val as T | undefined;
      if (val) onChange(val);
    });
  });
}

async function init() {
  const win = getCurrentWindow();

  el("btn-minimize").addEventListener("click", () => {
    win.minimize().catch(console.error);
  });
  el("btn-close").addEventListener("click", () => {
    win.close().catch(console.error);
  });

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

  btnCopy.addEventListener("click", async () => {
    const rec = currentSnapshot?.last_dictation;
    if (!rec) return;
    const text = transcriptView === "raw" ? rec.raw : rec.final_text;
    try {
      await invoke("copy_text", { text });
      copyLabel.textContent = "Copied";
      if (copyResetTimer !== null) window.clearTimeout(copyResetTimer);
      copyResetTimer = window.setTimeout(() => {
        copyLabel.textContent = "Copy";
      }, 1300);
    } catch (err) {
      console.error("Copy failed:", err);
    }
  });

  await listen<AppSnapshot>("engine-snapshot", (ev) => render(ev.payload));
  await listen<LevelsPayload>("mic-levels", (ev) => updateMeter(ev.payload.bands));

  const initial = await invoke<AppSnapshot>("get_snapshot");
  render(initial);
}

init().catch(console.error);
