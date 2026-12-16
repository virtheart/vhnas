/* VhNAS Web-OS 核心 —— API 封装 / 工具函数 / 应用注册 / 桌面·Dock·窗口·Launchpad 管理
 * 加载顺序：本文件必须最先加载（定义全局 API/Toast/Windows/Desktop/APPS），
 * 各 apps-*.js 随后向 APPS 注册 render 函数；desktop.html 的 onload 最后触发。 */
"use strict";

/* ---------------- API 封装（统一信封） ---------------- */
const API = {
  async get(path) {
    const res = await fetch(path);
    if (res.status === 401) { location.href = "/"; throw new Error("unauthorized"); }
    const data = await res.json();
    if (data.code !== 0) throw new Error(data.message || "请求失败");
    return data.data;
  },
  async send(path, method, body) {
    const opts = { method, headers: {} };
    if (body !== undefined && !(body instanceof Blob) && typeof body !== "string") {
      opts.headers["Content-Type"] = "application/json";
      opts.body = JSON.stringify(body);
    } else if (body !== undefined) {
      opts.body = body;
    }
    const res = await fetch(path, opts);
    if (res.status === 401) { location.href = "/"; throw new Error("unauthorized"); }
    const data = await res.json().catch(() => ({ code: 0, data: null, message: "ok" }));
    if (data.code !== 0) throw new Error(data.message || "请求失败");
    return data.data;
  },
};

/* ---------------- 工具函数 ---------------- */
function toast(msg, isErr) {
  const t = document.getElementById("toast");
  if (!t) return;
  t.textContent = msg;
  t.className = "toast show" + (isErr ? " err" : "");
  clearTimeout(t._timer);
  t._timer = setTimeout(() => (t.className = "toast"), 2600);
}
function fmtBytes(n) {
  if (n == null) return "-";
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0; let v = n;
  while (v >= 1024 && i < u.length - 1) { v /= 1024; i++; }
  return v.toFixed(v >= 100 || i === 0 ? 0 : 1) + " " + u[i];
}
function fmtTime(ts) {
  if (!ts) return "-";
  return new Date(ts * 1000).toLocaleString("zh-CN", { hour12: false });
}

/* ---------------- 应用注册表 ----------------
 * render 函数由各 apps-*.js 提供（脚本加载顺序：core.js 先于 apps-*.js，
 * 引用发生在 openApp 运行时，函数声明提升 + 全局可见即可）。 */
const APPS = {
  dashboard: { name: "仪表盘", glyph: "📊", render: () => AppDashboard },
  files: { name: "文件管理", glyph: "📁", render: () => AppFiles },
  storage: { name: "存储管理", glyph: "💾", render: () => AppStorage },
  settings: { name: "系统设置", glyph: "⚙️", render: () => AppSettings },
  monitor: { name: "系统监控", glyph: "📈", render: () => AppMonitor },
  profile: { name: "我的", glyph: "👤", render: () => AppProfile },
  backup: { name: "备份任务", glyph: "🗄️", placeholder: "备份任务将在 v0.5 提供" },
  photos: { name: "照片", glyph: "🖼️", render: () => AppPhotos },
  media: { name: "影视", glyph: "🎬", placeholder: "影视媒体库将在 v1.0 提供" },
};

/* ---------------- 桌面 & Dock & Launchpad 管理 ---------------- */
const Desktop = {
  username: "",
  prefs: null,
  /** Dock 左侧固定项：主界面 / 所有应用 / 我的 */
  FIXED_DOCK: ["dashboard", "launchpad", "profile"],
  /** 桌面图标区展示的真实应用（双击打开） */
  DESKTOP_ICONS: ["files", "photos", "storage", "monitor", "dashboard", "settings"],

  async init(username) {
    this.username = username;
    document.getElementById("topbar-user").textContent = username;
    await this.loadPrefs();
    Dock.build();
    this.buildDesktopIcons();
    this.applyWallpaper();
    this.refreshTopbar();
    setInterval(() => this.refreshTopbar(), 5000);
  },

  async loadPrefs() {
    try { this.prefs = await API.get("/api/desktop/prefs"); }
    catch { this.prefs = { wallpaper_path: null, dock_order: [], theme: "auto", dock_autohide: false }; }
  },

  applyWallpaper() {
    const el = document.getElementById("wallpaper");
    if (this.prefs && this.prefs.wallpaper_path) {
      el.style.backgroundImage = `url(/api/desktop/wallpaper?t=${Date.now()})`;
    } else {
      // 默认壁纸（内嵌静态资源，rust-embed 打包进二进制）
      el.style.backgroundImage = "url(/static/wallpaper-default.jpg)";
    }
    if (this.prefs && this.prefs.theme && this.prefs.theme !== "auto") {
      document.documentElement.dataset.theme = this.prefs.theme;
    } else {
      delete document.documentElement.dataset.theme;
    }
  },

  buildDesktopIcons() {
    const area = document.getElementById("desktop-area");
    area.innerHTML = "";
    for (const id of this.DESKTOP_ICONS) {
      const app = APPS[id];
      if (!app) continue;
      const icon = document.createElement("div");
      icon.className = "desk-icon";
      icon.innerHTML = `<span class="di-glyph">${app.glyph}</span><span class="di-name">${app.name}</span>`;
      icon.ondblclick = () => this.openApp(id);
      area.appendChild(icon);
    }
  },

  openApp(id) {
    const app = APPS[id];
    if (!app) return;
    if (app.placeholder) { toast(app.placeholder); return; }
    const existing = Windows.find(id);
    if (existing) { Windows.restore(existing); return; }
    Windows.create(id, app.name, app.glyph, app.render());
  },

  async refreshTopbar() {
    try {
      const s = await API.get("/api/system/status");
      const rss = s.rss_bytes ? ` · RSS ${fmtBytes(s.rss_bytes)}` : "";
      document.getElementById("topbar-metrics").textContent =
        `运行 ${Math.floor(s.uptime_secs / 60)} 分钟${rss} · 会话 ${s.sessions}`;
    } catch { /* 静默 */ }
  },

  async logout(ev) {
    ev.preventDefault();
    try { await API.send("/api/auth/logout", "POST"); } catch {}
    location.href = "/";
    return false;
  },
};

/* ---------------- Dock（固定 3 项 + 动态打开区） ---------------- */
const Dock = {
  build() {
    const box = document.getElementById("dock-items");
    if (!box) return;
    box.innerHTML = "";
    // 左侧固定项：主界面 / 所有应用 / 我的
    for (const kind of Desktop.FIXED_DOCK) {
      const item = document.createElement("div");
      item.className = "dock-item";
      if (kind === "launchpad") {
        item.dataset.app = "launchpad";
        item.innerHTML =
          `<span>🚀</span><span class="tip">所有应用</span>`;
        item.onclick = () => Launchpad.toggle();
      } else {
        item.dataset.app = kind;
        const app = APPS[kind];
        item.innerHTML =
          `<span>${app ? app.glyph : "❓"}</span><span class="tip">${app ? app.name : kind}</span><span class="dot"></span>`;
        item.onclick = () => Desktop.openApp(kind);
      }
      box.appendChild(item);
      if (kind === "dashboard") {
        const sep = document.createElement("div");
        sep.className = "dock-sep";
        box.appendChild(sep);
      }
    }
    // 分割线（固定区 | 动态打开区）
    const sep = document.createElement("div");
    sep.className = "dock-sep";
    box.appendChild(sep);
    // 动态打开区容器
    const open = document.createElement("div");
    open.className = "dock-open";
    open.id = "dock-open";
    box.appendChild(open);
    this.refresh();
  },

  /** 按当前打开窗口重渲染动态区；无打开应用时该区为空（Dock 收窄）。 */
  refresh() {
    const box = document.getElementById("dock-open");
    if (!box) return;
    box.innerHTML = "";
    for (const [id, el] of Windows.all) {
      const app = APPS[id];
      if (!app) continue;
      const item = document.createElement("div");
      item.className = "dock-item running";
      item.dataset.app = id;
      item.innerHTML =
        `<span>${app.glyph}</span><span class="tip">${app.name}</span><span class="dot"></span>`;
      item.onclick = () => {
        if (el.dataset.minimized) Windows.restore(el);
        else Windows.focus(el);
      };
      box.appendChild(item);
    }
  },
};

/* ---------------- Launchpad（所有应用，全屏覆盖层） ---------------- */
const Launchpad = {
  el: null,
  open: false,

  toggle() { this.open ? this.close() : this.show(); },

  show() {
    if (this.el) { this.el.remove(); }
    const overlay = document.createElement("div");
    overlay.className = "launchpad";
    overlay.id = "launchpad";
    const grid = document.createElement("div");
    grid.className = "lp-grid";
    for (const [id, app] of Object.entries(APPS)) {
      const cell = document.createElement("div");
      cell.className = "lp-app";
      cell.innerHTML = `<span class="lp-glyph">${app.glyph}</span><span class="lp-name">${app.name}</span>`;
      cell.onclick = (ev) => {
        ev.stopPropagation();
        this.close();
        Desktop.openApp(id);
      };
      grid.appendChild(cell);
    }
    overlay.appendChild(grid);
    // 点击空白处关闭（网格内已 stopPropagation）
    overlay.onclick = () => this.close();
    document.body.appendChild(overlay);
    this.el = overlay;
    this.open = true;
    requestAnimationFrame(() => overlay.classList.add("lp-visible"));
  },

  close() {
    if (!this.el) { this.open = false; return; }
    const overlay = this.el;
    this.el = null;
    this.open = false;
    overlay.classList.remove("lp-visible");
    setTimeout(() => overlay.remove(), 180);
  },
};

/* Esc 关闭 Launchpad */
document.addEventListener("keydown", (ev) => {
  if (ev.key === "Escape" && Launchpad.open) Launchpad.close();
});

/* ---------------- 窗口管理器 ---------------- */
const Windows = {
  z: 10,
  all: new Map(), // id -> element

  create(id, title, glyph, renderFn) {
    const el = document.createElement("div");
    el.className = "window";
    el.dataset.app = id;
    const n = this.all.size;
    const w = Math.min(860, window.innerWidth - 80);
    const h = Math.min(560, window.innerHeight - 140);
    el.style.width = w + "px";
    el.style.height = h + "px";
    el.style.left = 60 + n * 28 + "px";
    el.style.top = 56 + n * 24 + "px";
    el.innerHTML = `
      <div class="win-titlebar">
        <button class="win-ctl close" title="关闭"></button>
        <button class="win-ctl min" title="最小化"></button>
        <button class="win-ctl max" title="最大化"></button>
        <span class="win-title">${glyph} ${title}</span>
      </div>
      <div class="win-body"></div>`;
    document.getElementById("windows").appendChild(el);
    this.all.set(id, el);
    this.focus(el);
    el.querySelector(".close").onclick = () => this.close(id);
    el.querySelector(".min").onclick = () => this.minimize(el);
    el.querySelector(".max").onclick = () => this.toggleMax(el);
    const bar = el.querySelector(".win-titlebar");
    bar.addEventListener("mousedown", (ev) => {
      if (ev.target.classList.contains("win-ctl")) return;
      this.startDrag(el, ev);
    });
    bar.addEventListener("dblclick", (ev) => {
      if (!ev.target.classList.contains("win-ctl")) this.toggleMax(el);
    });
    renderFn(el.querySelector(".win-body"));
    Dock.refresh();
    return el;
  },

  find(id) { return this.all.get(id) || null; },

  focus(el) {
    document.querySelectorAll(".window").forEach((w) => (w.style.zIndex = 20));
    el.style.zIndex = ++this.z;
    // 最大化窗口点其他窗口还原大小
    document.querySelectorAll(".window.maximized").forEach((w) => {
      if (w !== el) w.classList.remove("maximized");
    });
  },

  close(id) {
    const el = this.all.get(id);
    if (el) { el.remove(); this.all.delete(id); }
    Dock.refresh();
  },

  minimize(el) {
    el.style.display = "none";
    el.dataset.minimized = "1";
  },

  restore(el) {
    el.style.display = "";
    delete el.dataset.minimized;
    this.focus(el);
  },

  toggleMax(el) {
    if (el.classList.contains("maximized")) {
      el.classList.remove("maximized");
      el.style.inset = "";
      el.style.left = el.dataset.left || "80px";
      el.style.top = el.dataset.top || "80px";
      el.style.width = el.dataset.w || "860px";
      el.style.height = el.dataset.h || "560px";
    } else {
      el.dataset.left = el.style.left;
      el.dataset.top = el.style.top;
      el.dataset.w = el.style.width;
      el.dataset.h = el.style.height;
      el.classList.add("maximized");
      el.style.left = "0"; el.style.top = "var(--topbar-h)";
      el.style.width = "100%"; el.style.height = `calc(100% - var(--topbar-h) - var(--dock-h) - 8px)`;
    }
  },

  startDrag(el, ev) {
    if (el.classList.contains("maximized")) {
      this.toggleMax(el);
    }
    const rect = el.getBoundingClientRect();
    const dx = ev.clientX - rect.left;
    const dy = ev.clientY - rect.top;
    const move = (e) => {
      el.style.left = Math.max(0, e.clientX - dx) + "px";
      el.style.top = Math.max(34, e.clientY - dy) + "px";
    };
    const up = () => {
      document.removeEventListener("mousemove", move);
      document.removeEventListener("mouseup", up);
    };
    document.addEventListener("mousemove", move);
    document.addEventListener("mouseup", up);
    this.focus(el);
  },
};
