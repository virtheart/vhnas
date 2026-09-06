/* 窗口应用：存储管理（APPS.storage） */
"use strict";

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
