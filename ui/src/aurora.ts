/** Folds of light along the bottom of the window that rise with the voice. */

interface Fold {
  /** Height at full voice, as a share of the window. */
  height: number;
  /** Waves across the window, and how fast they travel left (radians per second). */
  waves: number;
  speed: number;
  /** How far the cloth is twisted from its crest to its hem. */
  twist: number;
  /** Shift along the accent colors, so the folds differ. */
  tint: number;
  alpha: number;
}

// Back to front.
const FOLDS: Fold[] = [
  { height: 0.56, waves: 1.3, speed: 0.55, twist: 1.5, tint: 0.35, alpha: 0.5 },
  { height: 0.46, waves: 2.0, speed: 0.85, twist: 2.3, tint: 0.12, alpha: 0.75 },
  { height: 0.33, waves: 2.9, speed: 1.25, twist: 3.0, tint: -0.1, alpha: 1 },
];
const THREADS = 26;
const STEPS = 72;
/** The soft light under the threads is drawn this much smaller; scaling it up blurs it. */
const BLUR = 24;

export class Aurora {
  private readonly ctx: CanvasRenderingContext2D;
  private readonly haze = document.createElement("canvas");
  private readonly hazeCtx: CanvasRenderingContext2D;
  private time = 0;
  private blank = true;

  constructor(private readonly canvas: HTMLCanvasElement) {
    this.ctx = canvas.getContext("2d")!;
    this.hazeCtx = this.haze.getContext("2d")!;
  }

  /** `bands` are voice levels 0-1 from low to high; `hueAt` gives the accent from left to right. */
  draw(bands: Float32Array, dt: number, hueAt: (u: number, voice?: number) => number) {
    const voice = bands.reduce((a, b) => a + b, 0) / bands.length;
    if (voice < 0.001) {
      if (!this.blank) this.ctx.clearRect(0, 0, this.canvas.width, this.canvas.height);
      this.blank = true;
      return;
    }
    this.blank = false;
    this.time += dt * (0.7 + voice * 2.2);

    const { ctx, canvas, haze, hazeCtx } = this;
    const [w, h] = [canvas.clientWidth, canvas.clientHeight];
    const dpr = window.devicePixelRatio;
    fit(canvas, w * dpr, h * dpr);
    fit(haze, w / BLUR, h / BLUR);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, w, h);
    hazeCtx.setTransform(1 / BLUR, 0, 0, 1 / BLUR, 0, 0);
    hazeCtx.clearRect(0, 0, w, h);

    const style = getComputedStyle(canvas);
    const lightness = style.getPropertyValue("--glow-l").trim();
    const strength = parseFloat(style.getPropertyValue("--glow-a")) * Math.min(1, voice * 2.4);
    const paint = (alpha: number, tint: number) => {
      const g = ctx.createLinearGradient(0, 0, w, 0);
      for (let i = 0; i <= 6; i++) {
        const u = i / 6;
        const hue = hueAt(Math.max(0, Math.min(1, u + tint)), voice).toFixed(1);
        g.addColorStop(u, `hsl(${hue} 100% ${lightness} / ${alpha.toFixed(3)})`);
      }
      return g;
    };

    for (const fold of FOLDS) {
      const thread = (t: number) => this.thread(fold, t, bands, w, h);
      const body = thread(0);
      body.lineTo(w, h);
      body.lineTo(0, h);
      hazeCtx.fillStyle = paint(strength * fold.alpha * 0.55, fold.tint);
      hazeCtx.fill(body);
    }
    ctx.imageSmoothingQuality = "high";
    ctx.drawImage(haze, 0, 0, w, h);

    for (const fold of FOLDS) {
      for (let i = THREADS; i >= 0; i--) {
        const t = i / THREADS;
        // The crest shines, the cloth below it fades towards the hem.
        const alpha = i === 0 ? 1.5 : 0.62 * (1 - t) ** 1.3;
        if (alpha < 0.01) continue;
        ctx.strokeStyle = paint(Math.min(1, strength * fold.alpha * alpha), fold.tint + t * 0.2);
        ctx.lineWidth = i === 0 ? 1.8 : 1;
        ctx.stroke(this.thread(fold, t, bands, w, h));
      }
    }
  }

  /** One line of the cloth: `t` 0 is its crest, 1 its hem at the bottom edge. */
  private thread(fold: Fold, t: number, bands: Float32Array, w: number, h: number): Path2D {
    const path = new Path2D();
    for (let i = 0; i <= STEPS; i++) {
      const u = i / STEPS;
      const phase = fold.waves * u * 2 * Math.PI + this.time * fold.speed + fold.twist * t;
      const sway = 0.68 + 0.22 * Math.sin(phase) + 0.1 * Math.sin(phase * 1.7 + this.time * 0.4 + fold.waves);
      const y = h - levelAt(bands, u) * h * fold.height * 1.25 * sway * (1 - t);
      if (i === 0) path.moveTo(0, y);
      else path.lineTo(u * w, y);
    }
    return path;
  }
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
