// 360-degree photo viewer (equirectangular, 2:1). A WebGL fragment shader
// maps each screen pixel to a view ray, then to longitude/latitude in the
// image: no library, works the same in WebView2 (Windows) and WebKitGTK
// (Linux, Pi). Drag (mouse or finger) turns the view, the wheel or a pinch
// zooms. The image bytes come through `read_saved_file` as a blob URL,
// because WebGL refuses a cross-origin (asset protocol) image.
import { invoke, convertFileSrc, getCurrentWindow } from "./ipc.js";
import { openLightbox, setWindowFullscreen, waitForResize } from "./lightbox.js";
import { t } from "../i18n.js";

const FOV_MIN = (30 * Math.PI) / 180;
const FOV_MAX = (110 * Math.PI) / 180;
const FOV_START = (80 * Math.PI) / 180;
const PITCH_MAX = (89 * Math.PI) / 180;
// Slow turn shown until the operator touches the view: one turn a minute,
// drawn at most 25 times a second (cheap on the Pi).
const SPIN_RAD_S = (2 * Math.PI) / 60;
const SPIN_FRAME_MS = 40;

const VERTEX = `
attribute vec2 pos;
void main() { gl_Position = vec4(pos, 0.0, 1.0); }`;

const FRAGMENT = `
precision highp float;
uniform sampler2D tex;
uniform vec2 res;
uniform float yaw;
uniform float pitch;
uniform float fov;
const float PI = 3.141592653589793;
void main() {
  vec2 p = (gl_FragCoord.xy - 0.5 * res) / (0.5 * res.y);
  vec3 d = normalize(vec3(p, 1.0 / tan(0.5 * fov)));
  float cp = cos(pitch), sp = sin(pitch);
  d = vec3(d.x, d.y * cp + d.z * sp, -d.y * sp + d.z * cp);
  float cy = cos(yaw), sy = sin(yaw);
  d = vec3(d.x * cy + d.z * sy, d.y, -d.x * sy + d.z * cy);
  float lon = atan(d.x, d.z);
  float lat = asin(clamp(d.y, -1.0, 1.0));
  gl_FragColor = texture2D(tex, vec2(lon / (2.0 * PI) + 0.5, 0.5 - lat / PI));
}`;

/// An image is taken as a 360-degree photo when it is 2:1 (equirectangular).
export function isEquirect(w, h) {
  return w >= 256 && h > 0 && Math.abs(w / h - 2) < 0.02;
}

function loadImage(src) {
  return new Promise((resolve, reject) => {
    const img = new Image();
    img.onload = () => resolve(img);
    img.onerror = () => reject(new Error(`image: ${src}`));
    img.src = src;
  });
}

function mimeOf(path) {
  const ext = (path.split(".").pop() || "").toLowerCase();
  return { avif: "image/avif", png: "image/png", webp: "image/webp" }[ext] || "image/jpeg";
}

/// Same-origin copy of a saved image (blob URL); the caller revokes it.
async function loadSameOrigin(path) {
  const bytes = await invoke("read_saved_file", { path });
  const url = URL.createObjectURL(new Blob([bytes], { type: mimeOf(path) }));
  try {
    return { img: await loadImage(url), url };
  } catch (err) {
    URL.revokeObjectURL(url);
    throw err;
  }
}

function compile(gl, type, src) {
  const sh = gl.createShader(type);
  gl.shaderSource(sh, src);
  gl.compileShader(sh);
  if (!gl.getShaderParameter(sh, gl.COMPILE_STATUS)) {
    throw new Error(gl.getShaderInfoLog(sh) || "shader");
  }
  return sh;
}

/// Interactive view of one equirectangular image inside `host` (a canvas
/// fills it). It turns slowly until the first drag, zoom or key.
/// `destroy()` frees the WebGL context.
class PanoView {
  constructor(host, img) {
    this.host = host;
    this.canvas = document.createElement("canvas");
    this.canvas.className = "pano-canvas";
    host.appendChild(this.canvas);
    // preserveDrawingBuffer: the last frame stays shown when the panel is
    // hidden and shown again, or the window goes full screen.
    const gl = this.canvas.getContext("webgl", { antialias: false, preserveDrawingBuffer: true });
    if (!gl) throw new Error("WebGL indisponible");
    this.gl = gl;
    const prog = gl.createProgram();
    gl.attachShader(prog, compile(gl, gl.VERTEX_SHADER, VERTEX));
    gl.attachShader(prog, compile(gl, gl.FRAGMENT_SHADER, FRAGMENT));
    gl.linkProgram(prog);
    if (!gl.getProgramParameter(prog, gl.LINK_STATUS)) {
      throw new Error(gl.getProgramInfoLog(prog) || "program");
    }
    gl.useProgram(prog);
    const buf = gl.createBuffer();
    gl.bindBuffer(gl.ARRAY_BUFFER, buf);
    gl.bufferData(gl.ARRAY_BUFFER, new Float32Array([-1, -1, 1, -1, -1, 1, 1, 1]), gl.STATIC_DRAW);
    const loc = gl.getAttribLocation(prog, "pos");
    gl.enableVertexAttribArray(loc);
    gl.vertexAttribPointer(loc, 2, gl.FLOAT, false, 0, 0);
    this.u = {
      res: gl.getUniformLocation(prog, "res"),
      yaw: gl.getUniformLocation(prog, "yaw"),
      pitch: gl.getUniformLocation(prog, "pitch"),
      fov: gl.getUniformLocation(prog, "fov"),
    };
    // Textures above the GPU limit (the Pi's is small) are scaled down.
    const max = gl.getParameter(gl.MAX_TEXTURE_SIZE);
    let source = img;
    if (img.naturalWidth > max) {
      const c = document.createElement("canvas");
      c.width = max;
      c.height = Math.round((max * img.naturalHeight) / img.naturalWidth);
      c.getContext("2d").drawImage(img, 0, 0, c.width, c.height);
      source = c;
    }
    gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGB, gl.RGB, gl.UNSIGNED_BYTE, source);

    this.yaw = 0;
    this.pitch = 0;
    this.fov = FOV_START;
    this.pointers = new Map();
    this.pinch = 0;
    this.frame = null;
    this.spinning = true;
    this.lastTick = null;
    this.lastDraw = 0;
    this.bindInput();
    this.resizeObs = new ResizeObserver(() => this.draw());
    this.resizeObs.observe(host);
    // Redraw when the panel comes back into view (tab switch).
    this.visObs = new IntersectionObserver((entries) => {
      if (entries.some((e) => e.isIntersecting)) this.draw();
    });
    this.visObs.observe(this.canvas);
    this.draw();
  }

  stopSpin() {
    this.spinning = false;
  }

  bindInput() {
    const c = this.canvas;
    c.style.touchAction = "none";
    c.addEventListener("pointerdown", (e) => {
      this.stopSpin();
      c.setPointerCapture(e.pointerId);
      this.pointers.set(e.pointerId, { x: e.clientX, y: e.clientY });
      this.pinch = this.pinchDistance();
    });
    c.addEventListener("pointermove", (e) => {
      const prev = this.pointers.get(e.pointerId);
      if (!prev) return;
      const cur = { x: e.clientX, y: e.clientY };
      this.pointers.set(e.pointerId, cur);
      if (this.pointers.size >= 2) {
        const d = this.pinchDistance();
        if (this.pinch > 0 && d > 0) this.zoom(this.pinch / d);
        this.pinch = d;
      } else {
        // The scene follows the pointer: one view height = one fov.
        const k = this.fov / Math.max(1, c.clientHeight);
        this.turn(-(cur.x - prev.x) * k, (cur.y - prev.y) * k);
      }
    });
    const up = (e) => {
      this.pointers.delete(e.pointerId);
      this.pinch = this.pinchDistance();
    };
    c.addEventListener("pointerup", up);
    c.addEventListener("pointercancel", up);
    c.addEventListener(
      "wheel",
      (e) => {
        e.preventDefault();
        this.zoom(Math.exp(e.deltaY * 0.001));
      },
      { passive: false },
    );
  }

  pinchDistance() {
    if (this.pointers.size < 2) return 0;
    const [a, b] = [...this.pointers.values()];
    return Math.hypot(a.x - b.x, a.y - b.y);
  }

  turn(dYaw, dPitch) {
    this.stopSpin();
    this.yaw += dYaw;
    this.pitch = Math.max(-PITCH_MAX, Math.min(PITCH_MAX, this.pitch + dPitch));
    this.draw();
  }

  zoom(factor) {
    this.stopSpin();
    this.fov = Math.max(FOV_MIN, Math.min(FOV_MAX, this.fov * factor));
    this.draw();
  }

  /// Schedule a frame. While spinning, frames keep coming.
  draw() {
    if (this.frame !== null || !this.gl) return;
    this.frame = requestAnimationFrame((ts) => this.tick(ts));
  }

  tick(ts) {
    this.frame = null;
    if (!this.gl) return;
    if (this.spinning) {
      if (this.lastTick !== null) this.yaw += (SPIN_RAD_S * (ts - this.lastTick)) / 1000;
      this.lastTick = ts;
      this.frame = requestAnimationFrame((t2) => this.tick(t2));
      if (ts - this.lastDraw < SPIN_FRAME_MS) return;
    }
    this.lastDraw = ts;
    this.render();
  }

  render() {
    const gl = this.gl;
    // Hidden panel (other tab): keep the canvas and its last frame.
    if (this.host.clientWidth === 0 || this.host.clientHeight === 0) return;
    const dpr = window.devicePixelRatio || 1;
    const w = Math.floor(this.host.clientWidth * dpr);
    const h = Math.floor(this.host.clientHeight * dpr);
    if (this.canvas.width !== w || this.canvas.height !== h) {
      this.canvas.width = w;
      this.canvas.height = h;
    }
    gl.viewport(0, 0, w, h);
    gl.uniform2f(this.u.res, w, h);
    gl.uniform1f(this.u.yaw, this.yaw);
    gl.uniform1f(this.u.pitch, this.pitch);
    gl.uniform1f(this.u.fov, this.fov);
    gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
  }

  destroy() {
    this.resizeObs.disconnect();
    this.visObs.disconnect();
    if (this.frame !== null) cancelAnimationFrame(this.frame);
    this.gl.getExtension("WEBGL_lose_context")?.loseContext();
    this.gl = null;
    this.canvas.remove();
  }
}

// Inline view of the RX panel, and the fullscreen one.
let inline = null;
let full = null;
// Last mountPanorama call: an older one still loading gives up.
let mountSeq = 0;

/// Show `path` as a 360-degree view inside `host` (the RX panel). Returns
/// false when it is not a 2:1 image or WebGL is missing: the caller keeps
/// its flat image.
export async function mountPanorama(host, path) {
  unmountPanorama();
  const seq = ++mountSeq;
  let loaded;
  try {
    loaded = await loadSameOrigin(path);
  } catch (err) {
    console.error("pano load", err);
    return false;
  }
  if (seq !== mountSeq || !isEquirect(loaded.img.naturalWidth, loaded.img.naturalHeight)) {
    URL.revokeObjectURL(loaded.url);
    return false;
  }
  try {
    inline = new PanoView(host, loaded.img);
    return true;
  } catch (err) {
    console.error("pano view", err);
    return false;
  } finally {
    URL.revokeObjectURL(loaded.url);
  }
}

export function unmountPanorama() {
  mountSeq += 1;
  inline?.destroy();
  inline = null;
}

/// Open an image full screen: the 360-degree viewer for a 2:1 image, the
/// zoom/pan lightbox otherwise.
export async function openImage(path, alt) {
  if (opening || full) return;
  opening = true;
  try {
    await openImageOnce(path, alt);
  } finally {
    opening = false;
  }
}

let opening = false;

async function openImageOnce(path, alt) {
  const flat = () => openLightbox(convertFileSrc(path), alt);
  let loaded;
  try {
    loaded = await loadSameOrigin(path);
  } catch {
    return flat();
  }
  const { img, url } = loaded;
  if (!isEquirect(img.naturalWidth, img.naturalHeight)) {
    URL.revokeObjectURL(url);
    return flat();
  }
  const overlay = document.createElement("div");
  overlay.className = "pano-overlay";
  const close = document.createElement("button");
  close.type = "button";
  close.className = "pano-close";
  close.textContent = "✕";
  const hint = document.createElement("div");
  hint.className = "image-lightbox-hint";
  hint.textContent = t("pano.hint");
  // On-screen zoom: the Pi's touch screen has no wheel, keyboard or pinch.
  const zoomBar = document.createElement("div");
  zoomBar.className = "zoom-buttons";
  for (const [label, factor] of [["+", 1 / 1.25], ["−", 1.25]]) {
    const btn = document.createElement("button");
    btn.type = "button";
    btn.textContent = label;
    btn.addEventListener("click", () => full?.zoom(factor));
    zoomBar.appendChild(btn);
  }
  overlay.append(hint, close, zoomBar);
  document.body.appendChild(overlay);
  try {
    full = new PanoView(overlay, img);
  } catch (err) {
    console.error("pano view", err);
    overlay.remove();
    URL.revokeObjectURL(url);
    return flat();
  }
  URL.revokeObjectURL(url);
  overlay.prepend(full.canvas);
  let wasFullscreen = true;
  try {
    wasFullscreen = await getCurrentWindow().isFullscreen();
    if (!wasFullscreen) {
      const [w, h] = [window.innerWidth, window.innerHeight];
      await setWindowFullscreen(true);
      await waitForResize(w, h);
    }
  } catch (err) {
    console.error("pano fullscreen", err);
  }
  const keys = (e) => {
    const step = full.fov / 10;
    if (e.key === "Escape") shut();
    else if (e.key === "ArrowLeft") full.turn(-step, 0);
    else if (e.key === "ArrowRight") full.turn(step, 0);
    else if (e.key === "ArrowUp") full.turn(0, step);
    else if (e.key === "ArrowDown") full.turn(0, -step);
    else if (e.key === "+" || e.code === "NumpadAdd") full.zoom(1 / 1.15);
    else if (e.key === "-" || e.code === "NumpadSubtract") full.zoom(1.15);
    else return;
    e.preventDefault();
  };
  async function shut() {
    window.removeEventListener("keydown", keys);
    full?.destroy();
    full = null;
    overlay.remove();
    if (!wasFullscreen) await setWindowFullscreen(false);
  }
  close.addEventListener("click", shut);
  window.addEventListener("keydown", keys);
}
