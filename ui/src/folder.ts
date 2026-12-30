import { invoke } from "@tauri-apps/api/core";

export type Place = { dir: string; free: number | null; download: number };
type Folder = { path: string; parent: string | null; folders: string[] };

const el = <T extends HTMLElement>(id: string) => document.getElementById(id) as T;
const dialog = el<HTMLDialogElement>("folder");
const path = el<HTMLInputElement>("folder-path");
const list = el("folder-list");
const up = el<HTMLButtonElement>("folder-up");
const ok = el<HTMLButtonElement>("folder-ok");
const note = el("folder-note");

let shown: Folder | null = null;
let onPicked: (place: Place) => void = () => {};
let explain: (problem: string) => string = String;

const HINT = "A typeless-voice folder is created inside.";

function join(folder: string, name: string): string {
  if (!folder) return name;
  return folder.endsWith("\\") ? folder + name : `${folder}\\${name}`;
}

async function open(folder: string) {
  try {
    shown = await invoke<Folder>("list_folder", { path: folder });
  } catch (e) {
    note.textContent = explain(String(e));
    return;
  }
  const { path: here, parent, folders } = shown;
  path.value = here;
  path.placeholder = "Choose a disk";
  note.textContent = HINT;
  up.disabled = parent === null;
  ok.disabled = !here;
  list.replaceChildren(
    ...folders.map((name) => {
      const item = document.createElement("button");
      item.type = "button";
      item.className = "folder-item";
      const label = document.createElement("span");
      label.textContent = name;
      item.append(label);
      item.addEventListener("click", () => void open(join(here, name)));
      return item;
    }),
  );
  list.scrollTop = 0;
}

async function pick() {
  try {
    onPicked(await invoke<Place>("set_dir", { path: path.value }));
    dialog.close();
  } catch (e) {
    note.textContent = explain(String(e));
  }
}

/** Opens the folder screen at `dir`; it shows the closest folder that exists. */
export function chooseFolder(dir: string) {
  dialog.showModal();
  void open(dir);
}

export function wireFolder(picked: typeof onPicked, explainProblem: typeof explain) {
  onPicked = picked;
  explain = explainProblem;
  up.addEventListener("click", () => shown?.parent != null && void open(shown.parent));
  ok.addEventListener("click", () => void pick());
  el("folder-cancel").addEventListener("click", () => dialog.close());
  path.addEventListener("input", () => (ok.disabled = !path.value.trim()));
  path.addEventListener("keydown", (ev) => {
    if (ev.key === "Enter") void open(path.value);
  });
  dialog.addEventListener("pointerdown", (ev) => {
    if (ev.target === dialog) dialog.close();
  });
}
