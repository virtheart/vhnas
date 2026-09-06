/* 窗口应用：仪表盘（APPS.dashboard） */
"use strict";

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
