/* 窗口应用：系统监控（APPS.monitor，含回收站管理） */
"use strict";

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
