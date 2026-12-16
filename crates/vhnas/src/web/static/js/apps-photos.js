/* 窗口应用：照片（APPS.photos，V06）
 * 时间线/文件夹双视图 + 月/日分组瀑布流懒加载（游标 50/批）+
 * 详情层（大图 + EXIF 抽屉 + 分享/下载）+ 多选批量分享。
 * 依赖 core.js：API / toast / fmtTime / fmtBytes / Desktop / Windows。 */
"use strict";

const PHOTOS_THUMB_URL = (id) => `/api/photos/thumb?photo_id=${id}&size=t256`;

/* ---------------- 窗口渲染入口 ---------------- */
async function AppPhotos(body) {
  body.innerHTML = `
    <div class="ph-wrap">
      <div class="toolbar ph-toolbar">
        <div class="ph-viewsel">
          <button id="ph-v-timeline" class="btn-primary ph-viewbtn">时间线</button>
          <button id="ph-v-folder" class="ph-viewbtn">文件夹</button>
        </div>
        <select id="ph-filter-month" title="按月份筛选"><option value="">全部月份</option></select>
        <select id="ph-filter-camera" title="按设备筛选"><option value="">全部设备</option></select>
        <span style="flex:1"></span>
        <span class="muted" id="ph-stat"></span>
        <button id="ph-select-btn" onclick="PhotosApp.toggleSelect()">多选</button>
        <button onclick="PhotosApp.manageDirs()">管理目录</button>
        <button onclick="PhotosApp.reload()">刷新</button>
      </div>
      <div class="ph-body" id="ph-body"><div class="muted ph-loading">加载中…</div></div>
      <div class="ph-batchbar" id="ph-batchbar" style="display:none">
        <span>已选 <b id="ph-selcount">0</b> 张</span>
        <span style="flex:1"></span>
        <button class="btn-primary" onclick="PhotosApp.batchShare()">批量分享</button>
        <button onclick="PhotosApp.toggleSelect()">取消</button>
      </div>
    </div>`;
  const stat = body.querySelector("#ph-stat");
  const photosEnabled = await PhotosApp.ensureEnabled(body);
  if (!photosEnabled) return;

  try {
    const status = await API.get("/api/system/status");
    const ps = status.photos || { enabled: true, dirs: [], photo_count: 0 };
    stat.textContent = `${ps.photo_count} 张照片 · ${ps.dirs.length} 个目录`;
  } catch { /* 状态栏失败不阻断 */ }

  PhotosApp.body = body;
  body.querySelector("#ph-v-timeline").onclick = () => PhotosApp.switchView("timeline");
  body.querySelector("#ph-v-folder").onclick = () => PhotosApp.switchView("folder");
  body.querySelector("#ph-filter-month").onchange = () => PhotosApp.reload();
  body.querySelector("#ph-filter-camera").onchange = () => PhotosApp.reload();
  PhotosApp.view = "timeline";
  await PhotosApp.loadDirs();
  await PhotosApp.openTimeline();
}

const PhotosApp = {
  body: null,
  view: "timeline",        // timeline | folder
  cursor: null,            // "taken_at:photo_id" 或 null
  exhausted: false,        // 游标到头
  loading: false,          // 防重入
  dirs: [],                // 照片目录列表
  currentDir: null,        // 文件夹视图当前目录 id
  photos: [],              // 已加载照片卡片（筛选/详情/多选用）
  selection: new Set(),    // 多选集合（photo id）
  selectMode: false,
  observer: null,          // 触底哨兵

  /* 模块开关守卫：未启用时给引导按钮 */
  async ensureEnabled(body) {
    try {
      const mods = await API.get("/api/settings/modules");
      if (mods.modules && mods.modules.photos) return true;
    } catch { /* 拉取失败交给后续 API 报错 */ }
    body.querySelector("#ph-body").innerHTML = `
      <div class="ph-empty">
        <p>照片模块未启用。</p>
        <button class="btn-primary" onclick="PhotosApp.enableModule()">前往开启照片模块</button>
      </div>`;
    return false;
  },
  async enableModule() {
    try {
      await API.send("/api/settings/modules", "PUT", { photos: true });
      toast("照片模块已开启");
      this.reload();
    } catch (e) { toast(e.message, true); }
  },

  /* 目录列表（含管理动作） */
  async loadDirs() {
    try {
      const data = await API.get("/api/photos/dirs");
      this.dirs = data.dirs || [];
    } catch (e) { toast(e.message, true); this.dirs = []; }
  },
  manageDirs() {
    const lines = this.dirs.map((d) =>
      `• ${d.label}（${d.file_count} 张，${d.scan_state === "done" ? "已扫完" : d.scan_state === "running" ? "扫描中" : "异常"}）`).join("\n") || "（无）";
    const path = prompt(`已管理目录：\n${lines}\n\n输入要添加的绝对路径（留空取消）：`);
    if (!path) return;
    API.send("/api/photos/dirs", "POST", { path: path.trim() })
      .then(() => { toast("已添加，后台扫描中"); this.reload(); })
      .catch((e) => toast(e.message, true));
  },

  /* 视图切换 */
  switchView(v) {
    this.view = v;
    const tl = this.body.querySelector("#ph-v-timeline");
    const fd = this.body.querySelector("#ph-v-folder");
    tl.className = v === "timeline" ? "btn-primary ph-viewbtn" : "ph-viewbtn";
    fd.className = v === "folder" ? "btn-primary ph-viewbtn" : "ph-viewbtn";
    if (v === "timeline") this.openTimeline();
    else this.openFolderRoot();
  },

  /* 重置并重载当前视图（筛选变更/刷新） */
  async reload() {
    await this.loadDirs();
    if (this.view === "timeline") await this.openTimeline();
    else if (this.currentDir) await this.openFolder(this.currentDir);
    else await this.openFolderRoot();
  },

  /* ---------------- 时间线视图 ---------------- */
  async openTimeline() {
    this.resetFeed(this.body.querySelector("#ph-body"));
    const monthSel = this.body.querySelector("#ph-filter-month");
    const camSel = this.body.querySelector("#ph-filter-camera");
    monthSel.style.display = ""; camSel.style.display = "";
    await this.loadMore();
  },

  /* ---------------- 文件夹视图 ---------------- */
  async openFolderRoot() {
    await this.loadDirs();
    const box = this.resetFeed(this.body.querySelector("#ph-body"));
    this.body.querySelector("#ph-filter-month").style.display = "none";
    this.body.querySelector("#ph-filter-camera").style.display = "none";
    if (!this.dirs.length) {
      box.innerHTML = `<div class="ph-empty"><p>尚未添加照片目录。</p>
        <button class="btn-primary" onclick="PhotosApp.manageDirs()">添加照片目录</button></div>`;
      return;
    }
    box.innerHTML = `<div class="ph-dirlist">${this.dirs.map((d) => `
      <div class="ph-dir" onclick="PhotosApp.openFolder('${d.id}')">
        <span class="ph-dir-icon">📂</span>
        <span class="ph-dir-label">${PhotosApp.esc(d.label)}</span>
        <span class="muted">${d.file_count} 张 · ${d.scan_state === "done" ? "已扫完" : d.scan_state === "running" ? "扫描中…" : "扫描异常"}</span>
        <span style="flex:1"></span>
        <button onclick="event.stopPropagation();PhotosApp.rescan('${d.id}')">重扫</button>
        <button onclick="event.stopPropagation();PhotosApp.removeDir('${d.id}','${PhotosApp.escAttr(d.label)}')">移除</button>
      </div>`).join("")}</div>`;
  },
  async openFolder(dirId) {
    this.currentDir = dirId;
    this.resetFeed(this.body.querySelector("#ph-body"));
    await this.loadMore();
  },
  async rescan(id) {
    try { await API.send(`/api/photos/dirs/${id}/scan`, "POST"); toast("重扫已开始"); }
    catch (e) { toast(e.message, true); }
  },
  async removeDir(id, label) {
    if (!confirm(`移除照片目录「${label}」？索引将一并删除（源文件不受影响）。`)) return;
    try {
      await API.send(`/api/photos/dirs/${id}`, "DELETE");
      toast("已移除"); this.currentDir = null;
      await this.loadDirs(); this.openFolderRoot();
    } catch (e) { toast(e.message, true); }
  },

  /* ---------------- 数据流：游标懒加载 ---------------- */
  resetFeed(box) {
    if (this.observer) { this.observer.disconnect(); this.observer = null; }
    this.cursor = null; this.exhausted = false; this.loading = false;
    this.photos = []; this.selection.clear(); this.selectMode = false;
    this.updateBatchbar();
    box.innerHTML = `
      <div class="ph-feed" id="ph-feed"></div>
      <div class="ph-sentinel" id="ph-sentinel"><span class="muted">加载中…</span></div>`;
    return box.querySelector("#ph-feed");
  },

  async loadMore() {
    if (this.loading || this.exhausted) return;
    this.loading = true;
    const feed = this.body.querySelector("#ph-feed");
    const sentinel = this.body.querySelector("#ph-sentinel");
    if (!feed) { this.loading = false; return; }
    try {
      let page;
      if (this.view === "timeline") {
        // 月/设备筛选为前端对已加载数据的过滤（V05 API 不带筛选参数）；
        // 游标翻页保持全量序列，筛选在渲染层做（见 appendPage/visibleList）
        const q = new URLSearchParams();
        if (this.cursor) q.set("cursor", this.cursor);
        page = await API.get(`/api/photos/timeline?${q}`);
      } else {
        const q = new URLSearchParams({ dir_id: this.currentDir });
        if (this.cursor) q.set("cursor", this.cursor);
        page = await API.get(`/api/photos/folder?${q}`);
      }
      this.appendPage(page);
      this.cursor = page.next_cursor;
      if (!page.next_cursor) {
        this.exhausted = true;
        sentinel.innerHTML = this.photos.length
          ? `<span class="muted">— 已到底（${this.photos.length} 张） —</span>`
          : `<span class="muted">暂无照片。请先在右上角「管理目录」添加。</span>`;
      }
      this.observeSentinel();
    } catch (e) {
      sentinel.innerHTML = `<span class="badge warn">${PhotosApp.esc(e.message)}</span>`;
      this.exhausted = true;
    }
    this.loading = false;
  },

  /* 一页数据 → 月/日分组 DOM 追加；同时收集筛选下拉候选。
   * 月/设备筛选：V05 API 无筛选参数，前端在渲染层过滤——选中月份/设备时
   * 只展示匹配卡片（分组头按可见数据重建，由 renderFilters 驱动）。 */
  appendPage(page) {
    const feed = this.body.querySelector("#ph-feed");
    const camSel = this.body.querySelector("#ph-filter-camera");
    const camKnown = new Set([...camSel.options].map((o) => o.value));
    for (const mg of page.months || []) {
      for (const dg of mg.days || []) {
        for (const p of dg.photos || []) {
          this.photos.push({ ...p, monthKey: mg.month, day: dg.date });
          if (p.camera && !camKnown.has(p.camera)) {
            camKnown.add(p.camera);
            const o = document.createElement("option");
            o.value = p.camera; o.textContent = p.camera;
            camSel.appendChild(o);
          }
        }
      }
    }
    this.renderFeed();
  },

  /* 按当前筛选重建整个 feed（月/日分组 + 卡片；增量加载与筛选变更共用） */
  renderFeed() {
    const feed = this.body.querySelector("#ph-feed");
    if (!feed) return;
    const month = this.body.querySelector("#ph-filter-month").value;
    const camera = this.body.querySelector("#ph-filter-camera").value;
    const visible = this.photos
      .filter((p) => (!month || p.monthKey === month) && (!camera || p.camera === camera))
      .sort((a, b) => b.taken_at - a.taken_at || b.id - a.id);
    let html = "", lastMonth = "", lastDay = "";
    for (const p of visible) {
      if (p.monthKey !== lastMonth) {
        html += `<div class="ph-month" data-m="${p.monthKey}"><div class="ph-month-h">${p.monthKey}</div><div class="ph-days">`;
        lastMonth = p.monthKey; lastDay = "";
      }
      if (p.day !== lastDay) {
        if (lastDay) html += `</div></div>`; // 闭合上一个 day
        html += `<div class="ph-day" data-d="${p.day}"><div class="ph-day-h">${p.day}</div><div class="ph-grid">`;
        lastDay = p.day;
      }
      html += this.cardHtml(p);
    }
    if (lastDay) html += `</div></div>`; // 闭合最后一个 day
    if (lastMonth) html += `</div>`;     // 闭合最后一个 month
    feed.innerHTML = html || (this.photos.length
      ? `<div class="ph-empty"><p>当前筛选条件下没有照片</p></div>` : "");
  },

  /* 单张卡片；HEIC（无缩略图）用占位样式 */
  cardHtml(p) {
    const selected = this.selection.has(p.id) ? " selected" : "";
    const inner = p.heic
      ? `<div class="ph-thumb ph-heic"><span class="ph-heic-glyph">🎞️</span><span class="ph-heic-tag">HEIC</span></div>`
      : `<img class="ph-thumb" loading="lazy" src="${PHOTOS_THUMB_URL(p.id)}" alt="${PhotosApp.escAttr(p.file_name)}" data-pid="${p.id}">`;
    return `<div class="ph-card${selected}" data-pid="${p.id}" onclick="PhotosApp.cardClick(${p.id})">
      ${this.selectMode ? `<span class="ph-check${selected ? " on" : ""}">${this.selection.has(p.id) ? "✓" : ""}</span>` : ""}
      ${inner}
      <div class="ph-card-name">${PhotosApp.esc(p.file_name)}</div>
    </div>`;
  },

  /* 触底哨兵：进入视口即加载下一批 */
  observeSentinel() {
    const sentinel = this.body.querySelector("#ph-sentinel");
    if (!sentinel || this.exhausted) return;
    if (this.observer) this.observer.disconnect();
    this.observer = new IntersectionObserver((entries) => {
      if (entries.some((en) => en.isIntersecting)) this.loadMore();
    }, { root: this.body.querySelector(".ph-body"), rootMargin: "200px" });
    this.observer.observe(sentinel);
  },

  /* ---------------- 卡片点击：多选勾选 / 打开详情 ---------------- */
  cardClick(pid) {
    if (this.selectMode) {
      if (this.selection.has(pid)) this.selection.delete(pid);
      else this.selection.add(pid);
      const card = this.body.querySelector(`.ph-card[data-pid="${pid}"]`);
      if (card) {
        card.classList.toggle("selected", this.selection.has(pid));
        const chk = card.querySelector(".ph-check");
        if (chk) { chk.classList.toggle("on", this.selection.has(pid)); chk.textContent = this.selection.has(pid) ? "✓" : ""; }
      }
      this.updateBatchbar();
      return;
    }
    this.openDetail(pid);
  },
  toggleSelect() {
    this.selectMode = !this.selectMode;
    if (!this.selectMode) this.selection.clear();
    const btn = this.body.querySelector("#ph-select-btn");
    if (btn) { btn.className = this.selectMode ? "btn-primary" : ""; btn.textContent = this.selectMode ? "退出多选" : "多选"; }
    // 重渲染已加载卡片（勾选框显隐）
    for (const p of this.photos) {
      const card = this.body.querySelector(`.ph-card[data-pid="${p.id}"]`);
      if (!card) continue;
      const wrap = document.createElement("div");
      wrap.innerHTML = this.cardHtml(p);
      card.replaceWith(wrap.firstElementChild);
    }
    this.updateBatchbar();
  },
  updateBatchbar() {
    const bar = this.body.querySelector("#ph-batchbar");
    if (!bar) return;
    bar.style.display = this.selectMode ? "" : "none";
    this.body.querySelector("#ph-selcount").textContent = this.selection.size;
  },
  async batchShare() {
    if (!this.selection.size) { toast("请先勾选照片", true); return; }
    const ids = [...this.selection];
    if (!confirm(`为 ${ids.length} 张照片分别创建分享链接？`)) return;
    let okN = 0; const urls = []; let guided = false;
    for (const id of ids) {
      try {
        const r = await API.send("/api/photos/share", "POST", { photo_id: id });
        urls.push(`${location.origin}${r.url}`);
        okN++;
      } catch (e) {
        if (!guided && String(e.message).includes("存储根")) {
          toast("部分照片不在存储根覆盖内：可把照片目录同时添加为存储根", true);
          guided = true;
        }
        console.warn("share failed", id, e.message);
      }
    }
    if (okN) {
      prompt(`成功创建 ${okN} 个分享（复制保存）：`, urls.join("\n"));
      this.toggleSelect();
    }
  },

  /* ---------------- 详情层（遮罩 + 大图 + EXIF 抽屉） ---------------- */
  async openDetail(pid) {
    let detail;
    try { detail = await API.get(`/api/photos/photo/${pid}`); }
    catch (e) { toast(e.message, true); return; }
    const p = detail.photo;
    // 原图走 V06 新增的登录态照片端点（模块守卫 + 会话 Cookie），不用无认证直链
    const imgSrc = p.heic ? null : `/api/photos/photo/${pid}/file`;
    const mask = document.createElement("div");
    mask.className = "ph-detail-mask";
    mask.id = "ph-detail-mask";
    mask.innerHTML = `
      <div class="ph-detail" onclick="event.stopPropagation()">
        <div class="ph-detail-imgbox">
          ${imgSrc
            ? `<img class="ph-detail-img" src="${imgSrc}" alt="${PhotosApp.escAttr(p.file_name)}">`
            : `<div class="ph-thumb ph-heic ph-heic-big"><span class="ph-heic-glyph">🎞️</span><span class="ph-heic-tag">HEIC 无预览</span></div>`}
        </div>
        <aside class="ph-exif">
          <h4>${PhotosApp.esc(p.file_name)}</h4>
          <div class="ph-exif-rows">
            <div class="ph-exif-row"><span>目录</span><b>${PhotosApp.esc(detail.dir_label)}</b></div>
            <div class="ph-exif-row"><span>拍摄时间</span><b>${fmtTime(p.taken_at)}</b></div>
            <div class="ph-exif-row"><span>相机</span><b>${p.camera ? PhotosApp.esc(p.camera) : "未知"}</b></div>
            <div class="ph-exif-row"><span>尺寸</span><b>${p.width && p.height ? `${p.width} × ${p.height}` : "未知"}</b></div>
            <div class="ph-exif-row"><span>朝向</span><b>${p.orientation ?? "-"}</b></div>
            <div class="ph-exif-row"><span>GPS</span><b>${p.gps ? p.gps.map((g) => g.toFixed(4)).join(", ") : "无"}</b></div>
            <div class="ph-exif-row"><span>大小</span><b>${fmtBytes(p.size)}</b></div>
            <div class="ph-exif-row"><span>EXIF</span><b>${p.has_exif ? "有" : "无"}</b></div>
          </div>
          <div class="ph-detail-actions">
            <button class="btn-primary" onclick="PhotosApp.shareOne(${p.id})">分享</button>
            <button onclick="PhotosApp.downloadOne(${p.id})">下载</button>
            <button onclick="PhotosApp.closeDetail()">关闭</button>
          </div>
        </aside>
      </div>`;
    mask.onclick = () => this.closeDetail();
    document.body.appendChild(mask);
    const escHandler = (ev) => {
      if (ev.key === "Escape") { this.closeDetail(); document.removeEventListener("keydown", escHandler); }
    };
    document.addEventListener("keydown", escHandler);
  },
  closeDetail() {
    const m = document.getElementById("ph-detail-mask");
    if (m) m.remove();
  },
  shareOne(pid) {
    const exp = prompt("有效期（小时，留空 = 永久）：", "24");
    let expires = null;
    if (exp && !isNaN(Number(exp))) expires = Math.round(Number(exp) * 3600);
    API.send("/api/photos/share", "POST", { photo_id: pid, expires_in_secs: expires })
      .then((r) => prompt("分享链接（复制发送）：", `${location.origin}${r.url}`))
      .catch((e) => toast(e.message, true));
  },
  downloadOne(pid) {
    // 走已认证照片原图端点触发浏览器下载
    location.href = `/api/photos/photo/${pid}/file`;
  },

  /* ---------------- 工具 ---------------- */
  esc(s) {
    return String(s ?? "").replace(/[&<>"']/g, (c) =>
      ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
  },
  escAttr(s) { return this.esc(s); },
};
