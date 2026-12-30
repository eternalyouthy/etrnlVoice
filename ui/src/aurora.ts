/** A field of dots along the bottom of the window that swells with the voice, like a printed halftone. */

/** Distance between dots; the first one sits half a step from the left and bottom edges. */
const STEP = 13;
/** Seconds for the field to appear or fade out. */
const FADE = 0.3;
/** `--glow-a` of the dark theme, where the dots have their full opacity. */
const FULL_GLOW = 0.52;

export class Aurora {
  private readonly ctx: CanvasRenderingContext2D;
  private time = 0;
  /** How far the field has appeared, 0-1. */
  private presence = 0;

  constructor(private readonly canvas: HTMLCanvasElement) {
    this.ctx = canvas.getContext("2d")!;
  }

  /**
   * `bands` are voice levels 0-1 from low to high; `hueAt` gives the accent from left to right.
   * The field shows while `active`, even in silence; `still` freezes it and skips the fade.
   * Returns whether anything is left on the canvas.
   */
  draw(
    bands: Float32Array,
    dt: number,
    hueAt: (u: number, voice?: number) => number,
    active: boolean,
    still = false,
  ): boolean {
    const { ctx, canvas } = this;
    const wasVisible = this.presence > 0;
    const change = still ? 1 : dt / FADE;
    this.presence = clamp01(this.presence + (active ? change : -change));
    if (this.presence === 0) {
      if (wasVisible) {
        ctx.setTransform(1, 0, 0, 1, 0, 0);
        ctx.clearRect(0, 0, canvas.width, canvas.height);
      }
      return false;
    }

    const voice = bands.reduce((a, b) => a + b, 0) / bands.length;
    if (!still) this.time += dt * (0.7 + voice * 2.2);
    const { time } = this;

    const [w, h] = [canvas.clientWidth, canvas.clientHeight];
    const dpr = window.devicePixelRatio;
    fit(canvas, w * dpr, h * dpr);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, w, h);

    const style = getComputedStyle(canvas);
    const lightness = style.getPropertyValue("--glow-l").trim();
    const strength = (parseFloat(style.getPropertyValue("--glow-a")) / FULL_GLOW) * this.presence;
    const swell = 4.6 * clamp01(0.12 + voice * 1.7);

    for (let x = STEP / 2; x < w; x += STEP) {
      const u = x / w;
      const sway = 0.78 + 0.22 * Math.sin(u * 9 + time * 1.3) * Math.cos(u * 4 - time * 0.7);
      const top = 26 + levelAt(bands, u) * h * 0.72 * sway;
      const small = new Path2D();
      const large = new Path2D();
      for (let up = STEP / 2; up < top + 10; up += STEP) {
        const k = clamp01(1 - up / top);
        const radius = 0.7 + k ** 0.8 * swell;
        const path = k > 0.45 ? large : small;
        path.moveTo(x + radius, h - up);
        path.arc(x, h - up, radius, 0, 2 * Math.PI);
      }
      const color = `${hueAt(u, voice).toFixed(1)} 100% ${lightness}`;
      ctx.fillStyle = `hsl(${color} / ${(0.75 * strength).toFixed(3)})`;
      ctx.fill(small);
      // Large dots are fainter, so the bottom does not compete with the buttons.
      ctx.fillStyle = `hsl(${color} / ${(0.5 * strength).toFixed(3)})`;
      ctx.fill(large);
    }
    return true;
  }
}

function clamp01(x: number): number {
  return Math.max(0, Math.min(1, x));
}

function fit(canvas: HTMLCanvasElement, w: number, h: number) {
  const [pw, ph] = [Math.max(1, Math.round(w)), Math.max(1, Math.round(h))];
  if (canvas.width !== pw) canvas.width = pw;
  if (canvas.height !== ph) canvas.height = ph;
}

/** Level at `u` across the window: low sounds left, high ones right, blended so no band stands out. */
function levelAt(bands: Float32Array, u: number): number {
  let sum = 0;
  let weights = 0;
  for (let i = 0; i < bands.length; i++) {
    const d = (u * (bands.length - 1) - i) / 1.6;
    const weight = Math.exp(-d * d);
    sum += bands[i] * weight;
    weights += weight;
  }
  return sum / weights;
}
