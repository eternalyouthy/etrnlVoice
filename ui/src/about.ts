import { getVersion } from "@tauri-apps/api/app";
import { invoke } from "@tauri-apps/api/core";

/** The About dialog (about.html) of the program and of its setup, opened by the logo. */
export function wireAbout(): HTMLDialogElement {
  const el = (id: string) => document.getElementById(id)!;
  const about = el("about") as HTMLDialogElement;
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
  return about;
}
