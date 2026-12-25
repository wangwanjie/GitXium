import { Journal, canRun, initialState, run, switchTo } from "./graph.js?v=dev";
import { LANGUAGES, THEMES } from "./appearance.js?v=dev";

const SVG = "http://www.w3.org/2000/svg";
const $ = (selector) => document.querySelector(selector);

function svg(name, attributes = {}, text) {
  const element = document.createElementNS(SVG, name);
  for (const [key, value] of Object.entries(attributes)) {
    element.setAttribute(key, value);
  }
  if (text !== undefined) {
    element.textContent = text;
  }
  return element;
}

function html(name, className, text) {
  const element = document.createElement(name);
  if (className) {
    element.className = className;
  }
  if (text !== undefined) {
    element.textContent = text;
  }
  return element;
}

/* ---------- Playable repository ---------- */

const AUTHORS = ["Lin Chen", "Maya Novak", "Sora Tanaka"];
const LANE = 22;
const LEFT = 26;
const drawn = { edges: new Map(), rows: new Map(), last: 0 };
let rowHeight = 44;

// Two steps are in the log from the start, so that there is something to go back to
const journal = new Journal(initialState());
journal.record(run(journal.state, "commit"));
journal.record(run(journal.state, "commit"));

/** The oldest commit is the origin, so that new ones only move the camera and nothing else. */
function point(commit) {
  return { x: LEFT + commit.lane * LANE, y: -commit.column * rowHeight };
}

function edgePath(parent, child) {
  const from = point(parent);
  const to = point(child);
  if (from.x === to.x) {
    return `M${from.x} ${from.y}V${to.y}`;
  }
  const half = rowHeight / 2;
  if (to.x > from.x) {
    // A new lane leaves its parent at once and then runs straight
    const y = from.y - rowHeight;
    return `M${from.x} ${from.y}C${from.x} ${from.y - half} ${to.x} ${y + half} ${to.x} ${y}V${to.y}`;
  }
  // A merge runs straight and joins just before the merge commit
  const y = to.y + rowHeight;
  return `M${from.x} ${from.y}V${y}C${from.x} ${y - half} ${to.x} ${to.y + half} ${to.x} ${to.y}`;
}

/** Adds, updates and removes elements by key. Removed ones stay for their exit animation. */
function sync(known, layer, wanted, create, update) {
  for (const [key, element] of known) {
    if (!wanted.has(key)) {
      known.delete(key);
      element.classList.add("leaving");
      element.inert = true;
      setTimeout(() => element.remove(), 900);
    }
  }
  for (const [key, value] of wanted) {
    let element = known.get(key);
    if (!element) {
      element = create(value);
      known.set(key, element);
      layer.append(element);
    }
    update(element, value);
  }
}

function createRow(commit) {
  const row = html("div", "row");
  const dot = html("i", `dot lane-${commit.lane}`);
  dot.style.left = `${point(commit).x}px`;
  const refs = html("span", "refs");
  row.append(dot, refs, html("span", "subject", commit.message), html("em", "", AUTHORS[commit.id % AUTHORS.length]));
  // The rows do not fall in step
  row.style.setProperty("--delay", `${(commit.id * 5 % 8) * 0.03}s`);
  row.style.setProperty("--tilt", `${(commit.id % 5) - 2}deg`);
  return row;
}

function createRef(branch, head) {
  const chip = html("button", head ? "ref active" : "ref", branch.name);
  chip.type = "button";
  chip.dataset.branch = branch.name;
  chip.setAttribute("aria-label", head ? `当前分支 ${branch.name}` : `切换到分支 ${branch.name}`);
  return chip;
}

function drawRepository() {
  const { state } = journal;
  const byId = new Map(state.commits.map((commit) => [commit.id, commit]));
  const last = Math.max(...state.commits.map((commit) => commit.column));

  const edges = new Map();
  for (const commit of state.commits) {
    for (const parent of commit.parents) {
      const from = byId.get(parent);
      edges.set(`${parent}-${commit.id}`, { path: edgePath(from, commit), lane: Math.max(from.lane, commit.lane) });
    }
  }
  sync(drawn.edges, $("#graph"), edges, ({ lane }) => svg("path", { class: `edge lane-${lane}` }), (element, { path }) => {
    element.setAttribute("d", path);
  });

  const current = state.branches.find((branch) => branch.name === state.head).commit;
  sync(drawn.rows, $("#rows"), byId, createRow, (element, commit) => {
    element.style.top = `${point(commit).y - rowHeight / 2}px`;
    element.classList.toggle("current", commit.id === current);
    const chips = state.branches
      .filter((branch) => branch.commit === commit.id)
      .sort((a, b) => Number(b.name === state.head) - Number(a.name === state.head))
      .map((branch) => createRef(branch, branch.name === state.head));
    element.querySelector(".refs").replaceChildren(...chips);
  });

  // After the wreck the last commit stays where it is until the others have fallen
  $("#camera").classList.toggle("late", last < drawn.last - 1);
  drawn.last = last;
  $("#camera").style.transform = `translateY(${(last + 0.5) * rowHeight}px)`;
  $("#canvas").style.height = `${(last + 1) * rowHeight}px`;
}

function drawSteps() {
  const items = journal.steps.map((step, index) => {
    const undone = index >= journal.done;
    const item = html("li", undone ? "undone" : "");
    const text = html("div");
    text.append(html("strong", "", step.title), html("span", "", step.detail));
    const back = html("button", "", undone ? "重做到这里" : "回到这步之前");
    back.type = "button";
    back.dataset.step = undone ? index + 1 : index;
    back.setAttribute("aria-label", `${back.textContent}：${step.title} ${step.detail}`);
    item.append(text, back);
    return item;
  });
  $("#steps").replaceChildren(...items.reverse());
}

function drawPlay(message) {
  drawRepository();
  drawSteps();
  for (const button of document.querySelectorAll("#play [data-action]")) {
    const { action } = button.dataset;
    if (action === "undo") {
      button.disabled = !journal.canUndo;
    } else if (action === "redo") {
      button.disabled = !journal.canRedo;
    } else {
      button.disabled = !canRun(journal.state, action);
    }
  }
  // Only right after the wreck: whatever is done next brings the list back to life
  const latest = journal.steps[journal.done - 1];
  const wrecked = latest?.wreck === true;
  $("#gone").hidden = !wrecked;
  $("#play").classList.toggle("wrecked", wrecked);
  if (wrecked) {
    $("#gone-text").textContent = `${latest.detail}，分支也没了`;
  }
  if (message) {
    $("#log").textContent = message;
    $("#history").scrollTop = 0;
  }
}

function step(result) {
  if (journal.record(result)) {
    drawPlay(`${result.title}：${result.detail}。已存快照，可撤销。`);
  }
}

$("#play").addEventListener("click", (event) => {
  const { action, branch, step: target } = event.target.closest("button")?.dataset ?? {};
  if (branch) {
    step(switchTo(journal.state, branch));
  } else if (target !== undefined) {
    const forward = Number(target) > journal.done;
    if (journal.goTo(Number(target))) {
      drawPlay(forward ? "已重做到这一步。" : "仓库回到了这一步之前，后面的操作还能重做。");
    }
  } else if (action === "undo") {
    const undone = journal.steps[journal.done - 1];
    if (journal.undo()) {
      drawPlay(`已撤销「${undone.title}：${undone.detail}」，仓库回到这一步之前。`);
    }
  } else if (action === "redo") {
    if (journal.redo()) {
      const redone = journal.steps[journal.done - 1];
      drawPlay(`已重做「${redone.title}：${redone.detail}」。`);
    }
  } else if (action) {
    step(run(journal.state, action));
  }
});

drawPlay();
// Nothing moves until the first picture is there
requestAnimationFrame(() => requestAnimationFrame(() => $("#play").classList.add("ready")));

/* ---------- Appearance of the page ---------- */

const systemDark = matchMedia("(prefers-color-scheme: dark)");
const themeNames = { system: "跟随系统", light: "浅色", dark: "深色" };

function pageTheme() {
  return document.documentElement.dataset.theme ?? "system";
}

function isDark() {
  const theme = pageTheme();
  return theme === "dark" || (theme === "system" && systemDark.matches);
}

$("#theme-toggle").addEventListener("click", () => {
  const order = ["system", "light", "dark"];
  const next = order[(order.indexOf(pageTheme()) + 1) % order.length];
  if (next === "system") {
    delete document.documentElement.dataset.theme;
  } else {
    document.documentElement.dataset.theme = next;
  }
  try {
    localStorage.setItem("gitxium-theme", next);
  } catch {
    // Without storage the choice lasts until the page is closed
  }
  refreshAppearance();
});

/* ---------- Screenshots ---------- */

function drawShot(holder) {
  const { shot, alt } = holder.dataset;
  const name = `${shot}-${isDark() ? "dark" : "light"}`;
  let image = holder.querySelector("img");
  if (!image) {
    image = html("img");
    image.loading = "lazy";
    image.decoding = "async";
    image.width = 1800;
    image.height = 1126;
    image.sizes = "(max-width: 1020px) 92vw, 1200px";
    holder.append(image);
  }
  image.alt = alt;
  image.srcset = `assets/shots/${name}-900.webp 900w, assets/shots/${name}-1800.webp 1800w`;
  image.src = `assets/shots/${name}-1800.webp`;
}

function refreshAppearance() {
  $("#theme-toggle").textContent = `外观：${themeNames[pageTheme()]}`;
  document.querySelectorAll("[data-shot]").forEach(drawShot);
}

systemDark.addEventListener("change", refreshAppearance);
refreshAppearance();

$("#compare input").addEventListener("input", (event) => {
  $("#compare").style.setProperty("--at", `${event.target.value}%`);
});

/* ---------- Tabs ---------- */

function tabs(list, onSelect) {
  const buttons = [...list.querySelectorAll("[role=tab]")];
  const panel = document.getElementById(buttons[0].getAttribute("aria-controls"));
  const select = (button) => {
    for (const item of buttons) {
      item.setAttribute("aria-selected", String(item === button));
      item.tabIndex = item === button ? 0 : -1;
    }
    panel.setAttribute("aria-labelledby", button.id);
    onSelect(button.dataset);
  };
  list.addEventListener("click", (event) => {
    const button = event.target.closest("[role=tab]");
    if (button) {
      select(button);
    }
  });
  list.addEventListener("keydown", (event) => {
    const move = { ArrowRight: 1, ArrowDown: 1, ArrowLeft: -1, ArrowUp: -1 }[event.key];
    if (move) {
      event.preventDefault();
      const next = buttons[(buttons.indexOf(document.activeElement) + move + buttons.length) % buttons.length];
      next.focus();
      select(next);
    }
  });
}

const SETUPS = {
  claude: "claude mcp add gitxium -- gitxium mcp",
  codex: "codex mcp add gitxium -- gitxium mcp",
  cursor: `{
  "mcpServers": {
    "gitxium": {
      "command": "gitxium",
      "args": ["-C", "\${workspaceFolder}", "mcp"]
    }
  }
}`,
};

// Captured from the released 0.2.0 command line; only shortened
const SCENES = {
  push: [
    ["cmd", "$ gitxium --json push"],
    ["", '{\n  "ok": false,\n  "error": {'],
    ["warn", '    "code": "confirmation_required",'],
    ["", '    "preview": {\n      "summary": "push main to origin (1 new commit(s))",\n      "risk": "danger",\n      "undoable": false,\n      "commits": [{ "id": "9108f708…",\n                    "subject": "Warn when it gets too hot" }],'],
    ["warn", '      "notes": ["A push cannot be undone on the remote."]'],
    ["", "    }\n  }\n}"],
  ],
  secret: [
    ["cmd", "$ gitxium stage config.py"],
    ["", "暂存 config.py"],
    ["cmd", '$ gitxium commit -m "Add config"'],
    ["warn", "error[secret_detected]: 发现疑似密钥"],
    ["", "refusing to commit possible secrets: config.py:1 (anthropic_api_key)"],
    ["dim", "hint: Remove the secret from the staged change and rotate it if it was ever shared."],
  ],
  undo: [
    ["cmd", '$ gitxium commit -m "Warn when it gets too hot"'],
    ["", "提交 9108f708"],
    ["cmd", "$ gitxium undo"],
    ["warn", "撤销 1798185070902544 commit"],
    ["cmd", "$ gitxium journal"],
    ["", "1798185070902544 2026-12-25 07:51 UTC Cli 撤销 commit"],
    ["dim", "1798185070614074 2026-12-25 07:51 UTC Cli 提交 Warn when it gets too hot (undone)"],
  ],
};

function drawScene(name) {
  const lines = SCENES[name].map(([kind, text]) => html("span", kind && `t-${kind}`, `${text}\n`));
  $("#term").replaceChildren(...lines);
}

const TOUR = {
  history: ["professional-history", "专业模式的历史页面，左侧是分支列表，中间是彩色分支图，右侧是提交详情"],
  changes: ["professional-changes", "改动页面，文件分为已暂存和未暂存，右侧差异的每一行都能单独暂存"],
  handover: ["handover", "任务交接页面，列出 Agent 的说明、三个提交和改动的文件，Agent 自报的测试结果标明没有核实"],
  conflict: ["conflict", "三栏合并，左右是两个分支的内容，中间是合成结果，第一处冲突已经选好"],
  terminal: ["terminal", "改动页面下方打开了终端，显示带颜色的提交图"],
  image: ["image-diff", "同一张图片改动前后并排显示，白天变成了夜晚"],
  split: ["split-diff", "全屏的并排差异，左右两列分别是修改前和修改后，改动的字词有底色"],
  blame: ["blame", "逐行追溯，每段代码左侧标出提交说明和作者，还没提交的行单独标出"],
  palette: ["palette", "命令面板里输入 fix，列出匹配的命令、分支和提交"],
};

const [setupTabs, sceneTabs] = document.querySelectorAll(".tabs");
tabs(setupTabs, ({ setup }) => {
  $("#setup-code").textContent = SETUPS[setup];
  $("#copy").textContent = "复制";
});
tabs(sceneTabs, ({ scene }) => drawScene(scene));
for (const tour of document.querySelectorAll(".tour")) {
  const view = tour.querySelector(".tour-view");
  tabs(tour.querySelector(".tour-list"), (chosen) => {
    [view.dataset.shot, view.dataset.alt] = TOUR[chosen.tour];
    drawShot(view);
  });
}
drawScene("push");

async function copyFrom(source, button) {
  try {
    await navigator.clipboard.writeText(source.textContent);
    button.textContent = "已复制";
  } catch {
    // Clipboard access can be denied; select the text so that it can be copied by hand
    getSelection().selectAllChildren(source);
    button.textContent = "已选中，请手动复制";
  }
}

$("#copy").addEventListener("click", (event) => copyFrom($("#setup-code"), event.currentTarget));

for (const button of document.querySelectorAll("[data-copy]")) {
  button.addEventListener("click", () => copyFrom(document.getElementById(button.dataset.copy), button));
}

/* ---------- Theme and language demo ---------- */

const mini = $("#mini");
let language = LANGUAGES[0];

function drawMini() {
  const t = language.words;
  mini.lang = language.code;
  const bar = html("div", "mini-bar");
  bar.append(html("span", "mini-chip", "main"), html("span", "mini-chip", `${t.sync} ↑2`), html("span", "mini-chip", t.commit));
  const side = html("div", "mini-side");
  side.append(
    html("div", "", t.changes), html("div", "on", t.history), html("div", "", t.journal),
    html("div", "sub", t.branches), html("div", "", "feature/charts"), html("div", "", "fix/rounding"), html("div", "", "main"),
    html("div", "sub", t.remotes), html("div", "", "origin"),
  );
  const list = html("div", "mini-list");
  const rows = [
    ["main", "Add the power pin to the wiring table", "Maya Novak"],
    ["", "Warn when it gets too cold as well", "Lin Chen"],
    ["feature/web-dashboard", "Lay out readings in a grid", "Sora Tanaka"],
    ["", "Add the first dashboard page", "Sora Tanaka"],
    ["", "Merge fix/negative-values", "Lin Chen"],
    ["fix/negative-values", "Draw values below zero", "Sora Tanaka"],
    ["", "Merge feature/charts", "Lin Chen"],
    ["feature/charts", "Round values before drawing", "Maya Novak"],
  ];
  const lanes = [0, 0, 1, 1, 0, 1, 0, 1];
  const colors = ["var(--m-primary)", "", "var(--m-c2)", "var(--m-c2)", "", "var(--m-c3)", "", "var(--m-c4)"];
  const picture = svg("svg", { width: 44, height: rows.length * 38, "aria-hidden": "true" });
  const line = (d, color) => {
    const path = svg("path", { d, fill: "none", "stroke-width": 2 });
    path.style.stroke = color;
    picture.append(path);
  };
  line(`M10 19V${rows.length * 38}`, "var(--m-primary)");
  line("M28 95V133C28 152 10 146 10 165", "var(--m-c2)");
  line("M10 171C10 190 28 190 28 209C28 228 10 228 10 247", "var(--m-c3)");
  line("M10 247C10 266 28 266 28 285V304", "var(--m-c4)");
  rows.forEach(([ref, title, author], index) => {
    const row = html("div", index === 0 ? "mini-row on" : "mini-row");
    if (ref) {
      row.append(html("span", "mini-ref", ref));
    }
    row.append(html("span", "", title), html("em", "", author));
    list.append(row);
    const dot = svg("circle", { cx: lanes[index] ? 28 : 10, cy: index * 38 + 19, r: 5 });
    dot.style.fill = colors[index] || "var(--m-primary)";
    picture.append(dot);
  });
  list.append(picture);
  const center = html("div");
  center.append(html("div", "mini-search", t.search), list);
  const body = html("div", "mini-body");
  body.append(side, center);
  const foot = html("div", "mini-foot", `Agent · ${t.newBranch}`);
  foot.append(html("b", "", t.undoable));
  mini.replaceChildren(bar, body, foot);
}

function choice(holder, items, isOn, build, onPick) {
  const buttons = items.map((item) => {
    const button = html("button");
    button.type = "button";
    build(button, item);
    button.setAttribute("aria-pressed", String(isOn(item)));
    button.addEventListener("click", () => {
      buttons.forEach((other) => other.setAttribute("aria-pressed", String(other === button)));
      onPick(item);
    });
    return button;
  });
  holder.append(...buttons);
}

function applyTheme(theme) {
  for (const [key, value] of Object.entries(theme.colors)) {
    mini.style.setProperty(`--m-${key}`, value);
  }
}

const firstTheme = THEMES.find((theme) => theme.name === "Pine");
choice($("#swatches"), THEMES, (theme) => theme === firstTheme, (button, theme) => {
  const dot = html("i");
  dot.style.background = `linear-gradient(135deg, ${theme.colors.bg} 50%, ${theme.colors.primary} 50%)`;
  button.append(dot, theme.name);
}, applyTheme);
choice($("#langs"), LANGUAGES, (item) => item === language, (button, item) => {
  button.textContent = item.name;
  button.lang = item.code;
}, (item) => {
  language = item;
  drawMini();
});
applyTheme(firstTheme);
drawMini();

/* ---------- Download for this system ---------- */

function detectSystem() {
  const agent = navigator.userAgent;
  if (/Android|iPhone|iPad/.test(agent) || (/Macintosh/.test(agent) && navigator.maxTouchPoints > 1)) {
    return null;
  }
  if (/Windows/.test(agent)) {
    return "windows";
  }
  if (/Macintosh/.test(agent)) {
    return "mac";
  }
  return /Linux/.test(agent) ? "linux" : null;
}

const system = detectSystem();
if (system) {
  const group = $(`[data-os="${system}"]`);
  const link = group.querySelector("a");
  group.classList.add("yours");
  $("#download-main").href = link.href;
  const labels = { mac: "Mac 版", windows: "Windows 版", linux: "Linux 版" };
  $("#download-main").textContent = `下载 ${labels[system]}`;
  const notes = {
    mac: "0.2.0，免费。此按钮下载 Apple 芯片版，Intel 芯片请看全部版本",
    windows: "0.2.0，免费。Windows 10 1809 及以上，x64 安装程序",
    linux: "0.2.0，免费。x64 deb 软件包，AppImage 请看全部版本",
  };
  $("#download-note").textContent = notes[system];
}
