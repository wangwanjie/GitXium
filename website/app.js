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

/* ---------- Playable graph ---------- */

const graph = $("#graph");
const camera = svg("g", { class: "camera" });
const layers = { edges: svg("g"), nodes: svg("g"), flags: svg("g") };
camera.append(layers.edges, layers.nodes, layers.flags);
graph.append(camera);

const journal = new Journal(initialState());
const drawn = { edges: new Map(), nodes: new Map(), flags: new Map() };
let sizes = {};

function measure() {
  const { width, height } = graph.getBoundingClientRect();
  const small = width < 640;
  const gap = small ? 66 : Math.min(150, Math.max(104, width / 10));
  const lane = Math.min(small ? 70 : 104, (height - 90) / 2.4);
  const gutter = parseFloat(getComputedStyle($(".deck")).paddingLeft);
  sizes = { width, gap, lane, gutter, radius: small ? 14 : 19, top: small ? 72 : 88 };
}

function point(commit) {
  return { x: commit.column * sizes.gap, y: sizes.top + commit.lane * sizes.lane };
}

function edgePath(parent, child) {
  const from = point(parent);
  const to = point(child);
  if (from.y === to.y) {
    return `M${from.x} ${from.y}L${to.x} ${to.y}`;
  }
  const bend = sizes.gap;
  const half = bend / 2;
  if (to.y > from.y) {
    // A new lane leaves its parent at once and then runs straight
    const x = from.x + bend;
    return `M${from.x} ${from.y}C${from.x + half} ${from.y} ${x - half} ${to.y} ${x} ${to.y}L${to.x} ${to.y}`;
  }
  // A merge runs straight and joins just before the merge commit
  const x = to.x - bend;
  return `M${from.x} ${from.y}L${x} ${from.y}C${x + half} ${from.y} ${to.x - half} ${to.y} ${to.x} ${to.y}`;
}

/** Adds, updates and removes elements by key. Removed ones stay for their exit animation. */
function sync(kind, wanted, create, update) {
  const known = drawn[kind];
  for (const [key, element] of known) {
    if (!wanted.has(key)) {
      known.delete(key);
      element.classList.add("leaving");
      if (element.matches(".flag")) {
        element.removeAttribute("tabindex");
      }
      setTimeout(() => element.remove(), 1300);
    }
  }
  for (const [key, value] of wanted) {
    let element = known.get(key);
    if (!element) {
      element = create(value, key);
      known.set(key, element);
      layers[kind].append(element);
    }
    update(element, value, key);
  }
}

function drawGraph() {
  const { state } = journal;
  const byId = new Map(state.commits.map((commit) => [commit.id, commit]));
  const last = Math.max(...state.commits.map((commit) => commit.column));

  const edges = new Map();
  for (const commit of state.commits) {
    for (const parent of commit.parents) {
      edges.set(`${parent}-${commit.id}`, edgePath(byId.get(parent), commit));
    }
  }
  // The trunk comes in from outside the page: history did not start here
  edges.set("trunk", `M-4000 ${sizes.top}L0 ${sizes.top}`);
  sync("edges", edges, () => {
    const element = svg("path", { class: "edge entering", pathLength: 1 });
    // A leftover dash pattern leaves hairline gaps once the path is redrawn at another size
    element.addEventListener("animationend", () => element.classList.remove("entering"));
    return element;
  }, (element, path) => element.setAttribute("d", path));

  const nodes = new Map(state.commits.map((commit) => [commit.id, commit]));
  sync("nodes", nodes, (commit) => {
    const element = svg("g", { class: "node hidden" });
    const fall = svg("g", { class: "fall" });
    fall.append(svg("circle"), svg("text", {}, commit.message));
    fall.style.setProperty("--delay", `${(commit.id % 6) * 0.05}s`);
    element.append(fall);
    requestAnimationFrame(() => requestAnimationFrame(() => element.classList.remove("hidden")));
    return element;
  }, (element, commit) => {
    const { x, y } = point(commit);
    element.setAttribute("transform", `translate(${x} ${y})`);
    element.querySelector("circle").setAttribute("r", sizes.radius);
    element.querySelector("text").setAttribute("y", sizes.radius + 24);
  });

  const stacked = new Map();
  const flags = new Map();
  // The current branch sits closest to its commit
  const ordered = [...state.branches].sort((a, b) => Number(b.name === state.head) - Number(a.name === state.head));
  for (const branch of ordered) {
    const level = stacked.get(branch.commit) ?? 0;
    stacked.set(branch.commit, level + 1);
    flags.set(branch.name, { ...branch, level });
  }
  sync("flags", flags, (branch) => {
    const width = branch.name.length * 10 + 26;
    const half = width / 2;
    const element = svg("g", { class: "flag", role: "button", tabindex: 0 });
    element.append(
      svg("path", { d: `M${-half + 6} -44H${half - 6}Q${half} -44 ${half} -38V-2L0 -11L${-half} -2V-38Q${-half} -44 ${-half + 6} -44Z` }),
      svg("text", { y: -21 }, branch.name),
    );
    const activate = () => step(switchTo(journal.state, branch.name));
    element.addEventListener("click", activate);
    element.addEventListener("keydown", (event) => {
      if (event.key === "Enter" || event.key === " ") {
        event.preventDefault();
        activate();
      }
    });
    return element;
  }, (element, branch, name) => {
    const { x, y } = point(byId.get(branch.commit));
    const current = name === state.head;
    element.style.transform = `translate(${x}px, ${y - sizes.radius - 5 - branch.level * 46}px)`;
    element.classList.toggle("head", current);
    element.setAttribute("aria-label", current ? `当前分支 ${name}` : `切换到分支 ${name}`);
  });

  // Follow the newest commit once the history is wider than the page
  const room = sizes.width - sizes.gutter - 56;
  const shift = Math.min(sizes.gutter + 44, room - last * sizes.gap);
  camera.style.transform = `translateX(${shift}px)`;
}

function drawControls(message) {
  for (const button of document.querySelectorAll("[data-action]")) {
    const { action } = button.dataset;
    if (action === "undo") {
      button.disabled = !journal.canUndo;
    } else if (action === "redo") {
      button.disabled = !journal.canRedo;
    } else {
      button.disabled = !canRun(journal.state, action);
    }
  }
  if (message) {
    $("#log").textContent = message;
  }
}

function step(result) {
  if (journal.record(result)) {
    drawGraph();
    drawControls(`${result.title}：${result.detail}。已存快照，可撤销。`);
  }
}

$(".ops").addEventListener("click", (event) => {
  const action = event.target.closest("[data-action]")?.dataset.action;
  if (action === "undo") {
    const undone = journal.steps[journal.done - 1];
    if (journal.undo()) {
      drawGraph();
      drawControls(`已撤销「${undone.title}：${undone.detail}」，仓库回到这一步之前。`);
    }
  } else if (action === "redo") {
    if (journal.redo()) {
      const redone = journal.steps[journal.done - 1];
      drawGraph();
      drawControls(`已重做「${redone.title}：${redone.detail}」。`);
    }
  } else if (action) {
    step(run(journal.state, action));
  }
});

new ResizeObserver(() => {
  measure();
  drawGraph();
}).observe(graph);
drawControls();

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

// These exist in one appearance only
const FIXED_SHOTS = new Set(["blame-light-en", "split-diff-dark-en", "palette-dark-en"]);

function drawShot(holder) {
  const { shot, alt } = holder.dataset;
  const name = FIXED_SHOTS.has(shot) ? shot : `${shot}-${isDark() ? "dark" : "light"}`;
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

// Captured from the released 0.1.0 command line; only shortened
const SCENES = {
  push: [
    ["cmd", "$ gitxium --json push"],
    ["", '{\n  "ok": false,\n  "error": {'],
    ["warn", '    "code": "confirmation_required",'],
    ["", '    "preview": {\n      "summary": "push main to origin/main (1 commit(s) ahead)",\n      "risk": "danger",\n      "undoable": false,\n      "commits": [{ "id": "8056da64…",\n                    "subject": "Warn when it gets too hot" }],'],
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
    ["", "提交 8056da64"],
    ["cmd", "$ gitxium undo"],
    ["warn", "撤销 1798125706211879 commit"],
    ["cmd", "$ gitxium journal"],
    ["", "1798125706211879 2026-12-24 15:21 UTC Cli 撤销 commit"],
    ["dim", "1798125706076997 2026-12-24 15:21 UTC Cli 提交 Warn when it gets too hot (undone)"],
    ["", "1798125705797303 2026-12-24 15:21 UTC Cli 推送 main → origin"],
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
  split: ["split-diff-dark-en", "英文界面的并排差异，左右两列分别是修改前和修改后"],
  blame: ["blame-light-en", "英文界面的逐行追溯，每段代码左侧标出提交说明和作者"],
  palette: ["palette-dark-en", "英文界面的命令面板，列出同步、提交、撤销等命令和快捷键"],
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
