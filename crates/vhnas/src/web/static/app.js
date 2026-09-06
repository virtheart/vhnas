/* VhNAS Web-OS 前端 —— 原生 JS（无框架），窗口管理 + 三个窗口应用 + API 封装 */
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

/* ---------------- 桌面 & Dock & 窗口管理 ---------------- */
const APPS = {
  dashboard: { name: "仪表盘", glyph: "📊", render: AppDashboard },
  files: { name: "文件管理", glyph: "📁", render: AppFiles },
  storage: { name: "存储管理", glyph: "💾", render: AppStorage },
  settings: { name: "系统设置", glyph: "⚙️", render: AppSettings },
  monitor: { name: "系统监控", glyph: "📈", render: AppMonitor },
  backup: { name: "备份任务", glyph: "🗄️", placeholder: "备份任务将在 v0.5 提供" },
  photos: { name: "照片", glyph: "🖼️", placeholder: "照片管理将在 v0.5 提供" },
  media: { name: "影视", glyph: "🎬", placeholder: "影视媒体库将在 v1.0 提供" },
};

const Desktop = {
  username: "",
  prefs: null,

  async init(username) {
    this.username = username;
    document.getElementById("topbar-user").textContent = username;
    await this.loadPrefs();
    this.buildDock();
    this.buildDesktopIcons();
    this.applyWallpaper();
    this.refreshTopbar();
    setInterval(() => this.refreshTopbar(), 5000);
  },

  async loadPrefs() {
    try { this.prefs = await API.get("/api/desktop/prefs"); }
    catch { this.prefs = { wallpaper_path: null, dock_order: Object.keys(APPS), theme: "auto", dock_autohide: false }; }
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

  buildDock() {
    const box = document.getElementById("dock-items");
    box.innerHTML = "";
    const order = (this.prefs && this.prefs.dock_order) || Object.keys(APPS);
    for (const id of order) {
      const app = APPS[id];
      if (!app) continue;
      const item = document.createElement("div");
      item.className = "dock-item";
      item.dataset.app = id;
      item.innerHTML = `<span>${app.glyph}</span><span class="tip">${app.name}</span><span class="dot"></span>`;
      item.onclick = () => this.openApp(id);
      box.appendChild(item);
    }
  },

  buildDesktopIcons() {
    const area = document.getElementById("desktop-area");
    area.innerHTML = "";
    for (const id of ["files", "dashboard", "settings"]) {
      const app = APPS[id];
      const icon = document.createElement("div");
      icon.className = "desk-icon";
      icon.innerHTML = `<span class="di-glyph">${app.glyph}</span><span class="di-name">${app.name}</span>`;
      icon.ondblclick = () => this.openApp(id);
      icon.onclick = (ev) => { if (ev.detail === 1) {/* 单击不打开 */} };
      area.appendChild(icon);
    }
  },

  openApp(id) {
    const app = APPS[id];
    if (!app) return;
    if (app.placeholder) { toast(app.placeholder); return; }
    const existing = Windows.find(id);
    if (existing) { Windows.focus(existing); return; }
    Windows.create(id, app.name, app.glyph, app.render);
    const dockItem = document.querySelector(`.dock-item[data-app="${id}"]`);
    if (dockItem) dockItem.classList.add("running");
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
    const dockItem = document.querySelector(`.dock-item[data-app="${id}"]`);
    if (dockItem) dockItem.classList.remove("running");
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

/* 全局点击空白处恢复最小化窗口（走 Dock 点击） */
document.addEventListener("click", (ev) => {
  const item = ev.target.closest(".dock-item");
  if (!item) return;
  const el = Windows.find(item.dataset.app);
  if (el && el.dataset.minimized) Windows.restore(el);
});

/* ---------------- 窗口应用：仪表盘 ---------------- */
async function AppDashboard(body) {
  body.innerHTML = "<h3>仪表盘</h3><div class='cards' id='dash-cards'>加载中…</div>";
  try {
    const [status, roots] = await Promise.all([
      API.get("/api/system/status"),
      API.get("/api/storage/roots"),
    ]);
    let totalBytes = 0;
    let totalUsed = 0;
    const usedParts = await Promise.all(
      roots.map(async (r) => {
        try {
          const u = await API.get(`/api/storage/usage?root_id=${r.id}&path=`);
          return u.total_bytes;
        } catch { return 0; }
      }),
    );
    usedParts.forEach((v) => (totalUsed += v));
    const disks = await API.get("/api/storage/disks");
    disks.forEach((d) => (totalBytes += d.total_bytes));
    const usedPct = totalBytes ? ((totalUsed / totalBytes) * 100).toFixed(1) : "0";
    body.querySelector("#dash-cards").innerHTML = `
      <div class="card"><div class="c-label">存储总使用率</div><div class="c-value">${usedPct}<span class="c-unit"> %</span></div></div>
      <div class="card"><div class="c-label">已用空间</div><div class="c-value">${fmtBytes(totalUsed)}</div></div>
      <div class="card"><div class="c-label">总容量</div><div class="c-value">${fmtBytes(totalBytes)}</div></div>
      <div class="card"><div class="c-label">存储根</div><div class="c-value">${roots.length}<span class="c-unit"> 个</span></div></div>
      <div class="card"><div class="c-label">运行时长</div><div class="c-value">${Math.floor(status.uptime_secs / 60)}<span class="c-unit"> 分钟</span></div></div>
      <div class="card"><div class="c-label">活跃会话</div><div class="c-value">${status.sessions}</div></div>
      <div class="card"><div class="c-label">版本</div><div class="c-value" style="font-size:15px">${status.version}<span class="c-unit"> (${status.platform})</span></div></div>`;
    body.insertAdjacentHTML("beforeend",
      `<h4>快捷操作</h4>
       <button class="btn-primary" onclick="Desktop.openApp('files')">打开文件管理</button>
       <button onclick="Desktop.openApp('storage')">存储管理</button>
       <button onclick="Desktop.openApp('settings')">系统设置</button>`);
  } catch (e) {
    body.innerHTML += `<p class="badge warn">加载失败：${e.message}</p>`;
  }
}

/* ---------------- 窗口应用：文件管理 ---------------- */
async function AppFiles(body) {
  body.innerHTML = `
    <h3>文件管理</h3>
    <div class="toolbar">
      <select id="f-root"></select>
      <button onclick="Files.up()">上级</button>
      <button onclick="Files.mkdir()">新建文件夹</button>
      <button onclick="Files.pickUpload()">上传文件</button>
      <input type="file" id="f-upload" style="display:none" onchange="Files.upload(this)">
      <span class="muted" id="f-path">/</span>
      <span style="flex:1"></span>
      <button onclick="Files.refresh()">刷新</button>
    </div>
    <div class="progress" id="f-progress" style="display:none"><div class="bar"></div></div>
    <table class="file-table">
      <thead><tr><th>名称</th><th style="width:90px">大小</th><th style="width:150px">修改时间</th><th style="width:190px">操作</th></tr></thead>
      <tbody id="f-tbody"><tr><td colspan="4" class="muted">加载中…</td></tr></tbody>
    </table>`;
  const roots = await API.get("/api/storage/roots");
  const sel = body.querySelector("#f-root");
  if (!roots.length) {
    body.querySelector("#f-tbody").innerHTML =
      `<tr><td colspan="4">尚未添加存储根目录，请到「存储管理」添加。</td></tr>`;
    return;
  }
  roots.forEach((r) => {
    const o = document.createElement("option");
    o.value = r.id; o.textContent = r.label;
    sel.appendChild(o);
  });
  sel.onchange = () => Files.cd("");
  Files.rootSel = sel;
  Files.body = body;
  Files.cd("");
}

const Files = {
  cwd: "",
  rootSel: null,
  body: null,

  rootId() { return this.rootSel ? this.rootSel.value : ""; },

  async refresh() { await this.cd(this.cwd); },

  async cd(path) {
    this.cwd = path || "";
    this.body.querySelector("#f-path").textContent = "/" + this.cwd;
    const tbody = this.body.querySelector("#f-tbody");
    tbody.innerHTML = `<tr><td colspan="4" class="muted">加载中…</td></tr>`;
    try {
      const entries = await API.get(`/api/files?root_id=${this.rootId()}&path=${encodeURIComponent(this.cwd)}`);
      tbody.innerHTML = entries.length
        ? entries.map((f) => this.row(f)).join("")
        : `<tr><td colspan="4" class="muted">空目录</td></tr>`;
    } catch (e) {
      tbody.innerHTML = `<tr><td colspan="4" class="badge warn">${e.message}</td></tr>`;
    }
  },

  row(f) {
    const actions = f.is_dir
      ? `<button onclick="Files.cd('${f.rel_path}')">打开</button>`
      : `<button onclick="Files.download('${f.rel_path}')">下载</button>`;
    return `<tr>
      <td class="file-name" onclick="Files.open('${f.rel_path}')">${f.is_dir ? "📁" : "📄"} ${f.name}</td>
      <td>${f.is_dir ? "-" : fmtBytes(f.size)}</td>
      <td>${fmtTime(f.modified_at)}</td>
      <td>${actions}
        <button onclick="Files.rename('${f.rel_path}')">重命名</button>
        <button onclick="Files.del('${f.rel_path}')">删除</button></td>
    </tr>`;
  },

  open(rel) {
    API.get(`/api/files?root_id=${this.rootId()}&path=${encodeURIComponent(rel)}`)
      .then(() => this.cd(rel))
      .catch(() => toast("无法打开（可能是文件）", true));
  },
  up() {
    if (!this.cwd) return;
    const idx = this.cwd.lastIndexOf("/");
    this.cd(idx > 0 ? this.cwd.slice(0, idx) : "");
  },
  async mkdir() {
    const name = prompt("新文件夹名称：");
    if (!name) return;
    try {
      await API.send("/api/files/mkdir", "POST", { root_id: this.rootId(), path: this.cwd, name });
      toast("已创建"); this.refresh();
    } catch (e) { toast(e.message, true); }
  },
  rename(rel) {
    const name = rel.split("/").pop();
    const newName = prompt("重命名为：", name);
    if (!newName || newName === name) return;
    API.send("/api/files/rename", "POST", { root_id: this.rootId(), path: rel, new_name: newName })
      .then(() => { toast("已重命名"); this.refresh(); })
      .catch((e) => toast(e.message, true));
  },
  del(rel) {
    if (!confirm(`确定删除「${rel.split("/").pop()}」？（移入回收站）`)) return;
    fetch(`/api/files?root_id=${this.rootId()}&path=${encodeURIComponent(rel)}`, { method: "DELETE" })
      .then((r) => r.json())
      .then((d) => {
        if (d.code === 0) { toast("已移入回收站"); this.refresh(); }
        else toast(d.message, true);
      });
  },
  download(rel) {
    const pwd = ""; // 管理端下载无需密码
    location.href = `/api/files/content?root_id=${this.rootId()}&path=${encodeURIComponent(rel)}`;
  },
  pickUpload() { this.body.querySelector("#f-upload").click(); },
  upload(input) {
    const file = input.files[0];
    if (!file) return;
    const path = this.cwd ? `${this.cwd}/${file.name}` : file.name;
    const bar = this.body.querySelector("#f-progress");
    bar.style.display = "";
    const xhr = new XMLHttpRequest();
    xhr.open("PUT", `/api/files/content?root_id=${this.rootId()}&path=${encodeURIComponent(path)}`);
    xhr.upload.onprogress = (ev) => {
      if (ev.lengthComputable) {
        bar.querySelector(".bar").style.width = (ev.loaded / ev.total) * 100 + "%";
      }
    };
    xhr.onload = () => {
      bar.style.display = "none";
      bar.querySelector(".bar").style.width = "0";
      if (xhr.status === 200) { toast("上传完成"); this.refresh(); }
      else { let msg = "上传失败"; try { msg = JSON.parse(xhr.responseText).message; } catch {} toast(msg, true); }
    };
    xhr.send(file);
    input.value = "";
  },
};

/* ---------------- 窗口应用：存储管理 ---------------- */
async function AppStorage(body) {
  body.innerHTML = `
    <h3>存储管理</h3>
    <h4>存储根目录</h4>
    <div class="toolbar">
      <input id="s-path" placeholder="输入绝对路径，如 /Users/xxx/NAS" style="max-width:320px">
      <button class="btn-primary" onclick="StorageApp.add()">添加</button>
    </div>
    <div id="s-roots"></div>
    <h4>磁盘</h4>
    <div id="s-disks"></div>`;
  await StorageApp.refresh(body);
}

const StorageApp = {
  async refresh(body) {
    const rootsBox = body.querySelector("#s-roots");
    const disksBox = body.querySelector("#s-disks");
    const [roots, disks] = await Promise.all([
      API.get("/api/storage/roots"),
      API.get("/api/storage/disks"),
    ]);
    rootsBox.innerHTML = roots.length
      ? roots.map((r) => `
        <div class="set-row">
          <span class="set-label">💾 ${r.label}<span class="muted"> · ${r.path}</span></span>
          <span>
            <span class="badge">${fmtBytes(r.total_bytes ?? 0)}</span>
            <button onclick="StorageApp.remove('${r.id}')">移除</button>
          </span>
        </div>`).join("")
      : `<p class="muted">暂无存储根目录。添加后即可在「文件管理」中浏览。</p>`;
    disksBox.innerHTML = disks.map((d) => `
      <div class="set-row">
        <span class="set-label">Disk ${d.mount_point} <span class="muted">(${d.fs_type})</span></span>
        <span class="badge">${fmtBytes(d.available_bytes)} 可用 / ${fmtBytes(d.total_bytes)}</span>
      </div>`).join("");
  },
  async add() {
    const input = document.getElementById("s-path");
    const labelEl = prompt("显示名称（可留空自动取目录名）：") || "";
    try {
      await API.send("/api/storage/roots", "POST", { path: input.value.trim(), label: labelEl });
      toast("已添加"); await this.refresh(input.closest(".win-body"));
    } catch (e) { toast(e.message, true); }
  },
  async remove(id) {
    if (!confirm("移除该存储根？（不会删除文件）")) return;
    try {
      await API.send(`/api/storage/roots/${id}`, "DELETE");
      toast("已移除");
      const body = document.querySelector(".window[data-app='storage'] .win-body");
      if (body) await this.refresh(body);
    } catch (e) { toast(e.message, true); }
  },
};

/* ---------------- 窗口应用：系统设置 ---------------- */
async function AppSettings(body) {
  body.innerHTML = "<h3>系统设置</h3><div id='set-box'>加载中…</div>";
  const box = body.querySelector("#set-box");
  const [server, desktop] = await Promise.all([
    API.get("/api/settings/server"),
    API.get("/api/desktop/prefs"),
  ]);
  box.innerHTML = `
    <h4>服务器</h4>
    <div class="set-row"><span class="set-label">监听地址</span><input id="set-bind" value="${server.bind_addr}" style="max-width:180px"></div>
    <div class="set-row"><span class="set-label">端口 <span class="muted">修改后需重启</span></span><input id="set-port" type="number" value="${server.port}" style="max-width:100px"></div>
    <button class="btn-primary" onclick="SettingsApp.saveServer()">保存服务器配置</button>

    <h4>桌面外观</h4>
    <div class="set-row">
      <span class="set-label">自定义壁纸 <span class="muted">PNG/JPEG ≤10MB</span></span>
      <input type="file" id="set-wallpaper" accept=".png,.jpg,.jpeg" onchange="SettingsApp.uploadWallpaper(this)" style="max-width:220px">
    </div>
    <div class="set-row">
      <span class="set-label">主题</span>
      <select id="set-theme">
        <option value="auto">跟随系统</option>
        <option value="light">浅色</option>
        <option value="dark">深色</option>
      </select>
    </div>
    <div class="set-row">
      <span class="set-label">Dock 自动隐藏 <span class="muted">v0.1 占位</span></span>
      <label class="switch"><input type="checkbox" ${desktop.dock_autohide ? "checked" : ""} disabled><span class="track"></span></label>
    </div>
    <button class="btn-primary" onclick="SettingsApp.saveDesktop()">保存外观</button>
    <button onclick="SettingsApp.resetWallpaper()">恢复默认壁纸</button>

    <h4>模块管理</h4>
    <div class="set-row"><span class="set-label">照片管理 <span class="muted">v0.5 提供</span></span>
      <label class="switch"><input type="checkbox" disabled><span class="track"></span></label></div>
    <div class="set-row"><span class="set-label">影视媒体库 <span class="muted">v1.0 提供</span></span>
      <label class="switch"><input type="checkbox" disabled><span class="track"></span></label></div>

    <h4>账户</h4>
    <div class="set-row"><span class="set-label">修改管理员密码</span>
      <button onclick="SettingsApp.changePassword()">修改密码</button></div>

    <h4>关于</h4>
    <p class="muted">VhNAS v0.1 MVP · 纯 Rust 轻量 NAS · macOS（v0.1–v1.0 唯一验证平台）</p>`;
  document.getElementById("set-theme").value = desktop.theme || "auto";
}

const SettingsApp = {
  async saveServer() {
    try {
      await API.send("/api/settings/server", "PUT", {
        bind_addr: document.getElementById("set-bind").value,
        port: parseInt(document.getElementById("set-port").value, 10),
      });
      toast("已保存（端口修改需重启生效）");
    } catch (e) { toast(e.message, true); }
  },
  async saveDesktop() {
    try {
      await API.send("/api/desktop/prefs", "PUT", {
        theme: document.getElementById("set-theme").value,
      });
      toast("外观已保存");
      Desktop.loadPrefs().then(() => Desktop.applyWallpaper());
    } catch (e) { toast(e.message, true); }
  },
  async resetWallpaper() {
    try {
      await API.send("/api/desktop/prefs", "PUT", { wallpaper_path: "" });
      toast("已恢复默认壁纸");
      Desktop.loadPrefs().then(() => Desktop.applyWallpaper());
    } catch (e) { toast(e.message, true); }
  },
  uploadWallpaper(input) {
    const file = input.files[0];
    if (!file) return;
    if (file.size > 10 * 1024 * 1024) { toast("壁纸超过 10MB", true); return; }
    const xhr = new XMLHttpRequest();
    xhr.open("POST", `/api/desktop/wallpaper?filename=${encodeURIComponent(file.name)}`);
    xhr.onload = () => {
      if (xhr.status === 200) {
        toast("壁纸已更新");
        Desktop.loadPrefs().then(() => Desktop.applyWallpaper());
      } else {
        let msg = "上传失败"; try { msg = JSON.parse(xhr.responseText).message; } catch {}
        toast(msg, true);
      }
    };
    xhr.send(file);
    input.value = "";
  },
  changePassword() {
    const oldp = prompt("当前密码：");
    if (!oldp) return;
    const newp = prompt("新密码（至少 6 位）：");
    if (!newp) return;
    API.send("/api/auth/password", "POST", { old_password: oldp, new_password: newp })
      .then(() => toast("密码已修改，请重新登录"))
      .catch((e) => toast(e.message, true));
  },
};

/* ---------------- 窗口应用：系统监控 ---------------- */
async function AppMonitor(body) {
  body.innerHTML = `
    <h3>系统监控</h3>
    <div class="cards" id="m-cards">加载中…</div>
    <h4>回收站</h4>
    <table class="file-table"><thead><tr><th>原路径</th><th>大小</th><th>删除时间</th><th style="width:150px">操作</th></tr></thead>
    <tbody id="m-trash"></tbody></table>`;
  try {
    const [status, trash] = await Promise.all([
      API.get("/api/system/status"),
      API.get("/api/files/trash"),
    ]);
    body.querySelector("#m-cards").innerHTML = `
      <div class="card"><div class="c-label">内存 (RSS)</div><div class="c-value">${status.rss_bytes ? fmtBytes(status.rss_bytes) : "见验收脚本"}</div></div>
      <div class="card"><div class="c-label">运行时长</div><div class="c-value">${Math.floor(status.uptime_secs / 60)}<span class="c-unit"> 分</span></div></div>
      <div class="card"><div class="c-label">活跃会话</div><div class="c-value">${status.sessions}</div></div>
      <div class="card"><div class="c-label">回收站条目</div><div class="c-value">${trash.length}</div></div>`;
    const tbody = body.querySelector("#m-trash");
    tbody.innerHTML = trash.length
      ? trash.map((t) => `
        <tr><td>${t.orig_rel_path}</td><td>${fmtBytes(t.size)}</td><td>${fmtTime(t.deleted_at)}</td>
        <td><button onclick="MonitorApp.restore(${t.id})">恢复</button>
        <button onclick="MonitorApp.purge(${t.id})">彻底删除</button></td></tr>`).join("")
      : `<tr><td colspan="4" class="muted">回收站为空</td></tr>`;
  } catch (e) {
    body.innerHTML += `<p class="badge warn">${e.message}</p>`;
  }
}

const MonitorApp = {
  async restore(id) {
    try { await API.send("/api/files/trash/restore", "POST", { entry_id: id }); toast("已恢复"); }
    catch (e) { toast(e.message, true); }
  },
  async purge(id) {
    if (!confirm("彻底删除该条目？不可恢复！")) return;
    try {
      await API.send(`/api/files/trash?entry_id=${id}`, "DELETE");
      toast("已彻底删除");
    } catch (e) { toast(e.message, true); }
  },
};
