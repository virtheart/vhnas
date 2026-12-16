/* 窗口应用：系统设置 + 我的（APPS.settings / APPS.profile） */
"use strict";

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
    <div class="set-row"><span class="set-label">照片管理 <span class="muted">时间线浏览 · 分享</span></span>
      <label class="switch"><input type="checkbox" id="set-mod-photos" onchange="SettingsApp.setModule('photos', this.checked)"><span class="track"></span></label></div>
    <div class="set-row"><span class="set-label">影视媒体库 <span class="muted">v1.0 提供</span></span>
      <label class="switch"><input type="checkbox" disabled><span class="track"></span></label></div>

    <h4>账户</h4>
    <div class="set-row"><span class="set-label">修改管理员密码</span>
      <button onclick="SettingsApp.changePassword()">修改密码</button></div>

    <h4>关于</h4>
    <p class="muted">VhNAS v0.1 MVP · 纯 Rust 轻量 NAS · macOS（v0.1–v1.0 唯一验证平台）</p>`;
  document.getElementById("set-theme").value = desktop.theme || "auto";
  // 照片模块开关初始状态（从模块配置拉取）
  try {
    const mods = await API.get("/api/settings/modules");
    document.getElementById("set-mod-photos").checked = !!(mods.modules && mods.modules.photos);
  } catch { /* 拉取失败保持默认关 */ }
}

const SettingsApp = {
  async setModule(name, enabled) {
    try {
      await API.send("/api/settings/modules", "PUT", { [name]: enabled });
      toast(enabled ? "模块已开启" : "模块已关闭");
    } catch (e) {
      toast(e.message, true);
      // 回滚开关显示
      document.getElementById(`set-mod-${name}`).checked = !enabled;
    }
  },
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

/* ---------------- 窗口应用：我的（个人偏好） ---------------- */
async function AppProfile(body) {
  body.innerHTML = "<h3>我的</h3><div id='profile-box'>加载中…</div>";
  const [prefs, status] = await Promise.all([
    API.get("/api/desktop/prefs"),
    API.get("/api/system/status"),
  ]);
  const theme = prefs.theme || "auto";
  const hide = prefs.dock_autohide ? "checked" : "";
  body.querySelector("#profile-box").innerHTML = `
    <div class="set-row"><span class="set-label">👤 ${Desktop.username}<span class="muted"> · 管理员</span></span>
      <span class="badge">在线</span></div>
    <div class="set-row"><span class="set-label">服务运行时长</span>
      <span class="badge">${Math.floor(status.uptime_secs / 60)} 分钟</span></div>

    <h4>我的偏好</h4>
    <div class="set-row">
      <span class="set-label">主题</span>
      <select id="pf-theme">
        <option value="auto">跟随系统</option>
        <option value="light">浅色</option>
        <option value="dark">深色</option>
      </select>
    </div>
    <div class="set-row">
      <span class="set-label">Dock 自动隐藏</span>
      <label class="switch"><input type="checkbox" id="pf-autohide" ${hide}><span class="track"></span></label>
    </div>
    <button class="btn-primary" onclick="ProfileApp.save()">保存偏好</button>
    <h4>账户</h4>
    <div class="set-row"><span class="set-label">修改管理员密码</span>
      <button onclick="ProfileApp.changePassword()">修改密码</button></div>`;
  document.getElementById("pf-theme").value = theme;
}

const ProfileApp = {
  async save() {
    try {
      await API.send("/api/desktop/prefs", "PUT", {
        theme: document.getElementById("pf-theme").value,
        dock_autohide: document.getElementById("pf-autohide").checked,
      });
      toast("偏好已保存");
      Desktop.loadPrefs().then(() => Desktop.applyWallpaper());
    } catch (e) { toast(e.message, true); }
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
