/* 窗口应用：文件管理（APPS.files） */
"use strict";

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
