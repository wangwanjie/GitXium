import { LIVE } from "./live.js?v=dev";
import { detectSystem, isHandheld } from "./system.js?v=dev";

const $ = (selector) => document.querySelector(selector);
const root = document.documentElement;
const language = root.lang === "en" ? "en" : "zh";
const calm = matchMedia("(prefers-reduced-motion: reduce)");

const WORDS = {
  zh: {
    copy: "复制",
    copied: "已复制",
    selected: "已选中，请手动复制",
    mac: ["下载 macOS 版", "版本 0.3.5，Apple 芯片，35 MB。Intel 芯片请看其他版本"],
    windows: ["下载 Windows 版", "版本 0.3.5，安装程序，29 MB"],
    linux: ["下载 Linux 版", "版本 0.3.5，deb 软件包，35 MB。也有 AppImage"],
    handheld: ["把网址发到电脑", "GitXium 是电脑软件，支持 macOS、Windows、Linux。在电脑上打开 gitxium.vanjay.cn 下载"],
    sent: "网址已复制，粘贴发给自己，在电脑上打开",
  },
  en: {
    copy: "Copy",
    copied: "Copied",
    selected: "Selected, copy it by hand",
    mac: ["Download for macOS", "Version 0.3.5 for Apple silicon, 35 MB. For Intel, see other versions"],
    windows: ["Download for Windows", "Version 0.3.5, installer, 29 MB"],
    linux: ["Download for Linux", "Version 0.3.5, deb package, 35 MB. There is an AppImage too"],
    handheld: ["Send the link to my computer", "GitXium runs on macOS, Windows and Linux. Open gitxium.vanjay.cn on your computer to download it"],
    sent: "Link copied. Paste it to yourself and open it on your computer",
  },
}[language];

/** Runs once, when the element is scrolled into view. */
function whenSeen(element, run, threshold = 0.2) {
  const observer = new IntersectionObserver((entries) => {
    if (entries.some((entry) => entry.isIntersecting)) {
      observer.disconnect();
      run();
    }
  }, { threshold });
  observer.observe(element);
}

/** Without storage a choice lasts until the page is closed. */
function store(key, value) {
  try {
    localStorage.setItem(key, value);
    return true;
  } catch {
    return false;
  }
}

/* ---------- Switches ---------- */

function movePlate(group) {
  const pressed = group.querySelector("[aria-pressed=true]");
  const plate = group.querySelector(".plate");
  plate.style.width = `${pressed.offsetWidth}px`;
  plate.style.height = `${pressed.offsetHeight}px`;
  // The theme names take several rows
  plate.style.transform = `translate(${pressed.offsetLeft}px, ${pressed.offsetTop}px)`;
}

for (const group of document.querySelectorAll(".segments")) {
  const plate = document.createElement("span");
  plate.className = "plate";
  group.prepend(plate);
  group.classList.add("sliding");
  // Also places the plate for the first time
  new ResizeObserver(() => movePlate(group)).observe(group);
}

function press(name, value) {
  const buttons = [...document.querySelectorAll(`button[data-${name}]`)];
  buttons.forEach((button) => button.setAttribute("aria-pressed", String(button.dataset[name] === value)));
  movePlate(buttons[0].parentElement);
}

function choose(name, onChoose) {
  for (const button of document.querySelectorAll(`button[data-${name}]`)) {
    button.addEventListener("click", () => {
      press(name, button.dataset[name]);
      onChoose(button.dataset[name]);
    });
  }
}

press("appearance", root.dataset.theme ?? "system");
choose("appearance", (appearance) => {
  if (appearance === "system") {
    delete root.dataset.theme;
  } else {
    root.dataset.theme = appearance;
  }
  store("gitxium-theme", appearance);
});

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

choose("mode", (mode) => {
  $("#mode-view").dataset.mode = mode;
});
let latestLook;
choose("look", async (look) => {
  latestLook = look;
  const next = new Image();
  next.src = new URL(`assets/shots/${language}/theme-${look}.webp`, import.meta.url).href;
  try {
    await next.decode();
  } catch {
    // Offline or blocked: the picture stays as it is
    return;
  }
  if (look === latestLook) {
    $("#look-view").src = next.src;
  }
});
choose("setup", (setup) => {
  $("#setup-code").textContent = SETUPS[setup];
  $("[data-copy=setup-code]").textContent = WORDS.copy;
});

press("language", root.dataset.language ?? "system");
choose("language", (choice) => {
  const target = new URL(location.href);
  target.searchParams.delete("lang");
  if (!store("gitxium-language", choice)) {
    target.searchParams.set("lang", choice);
  }
  // The other language opens at the section that is being read
  const sections = [...document.querySelectorAll("section[id]")];
  target.hash = sections.filter((section) => section.getBoundingClientRect().top < innerHeight / 2).pop()?.id ?? "";
  // start.js goes to the right page from here; this keeps the Back button for real pages
  history.replaceState(null, "", target);
  const system = /^zh\b/i.test(navigator.languages?.[0] ?? navigator.language) ? "zh" : "en";
  if ((choice === "system" ? system : choice) !== language) {
    location.reload();
  }
});

/* ---------- Pictures with working buttons ---------- */

function startLive(holder) {
  const name = holder.dataset.live;
  const { size, states } = LIVE[language][name];
  const shot = holder.querySelector(".shot");
  const frame = holder.querySelector(".frame");
  const images = [...frame.querySelectorAll("img")];
  const say = holder.querySelector(".say");
  const originals = images.map((image) => image.getAttribute("srcset"));
  let latest = 0;

  const source = (state, index) => new URL(`assets/shots/${language}/${name}-${state}-${index === 0 ? "light" : "dark"}.webp`, import.meta.url).href;
  const shown = () => images.findIndex((image) => image.offsetParent !== null);

  function load(state) {
    const image = new Image();
    image.src = source(state, shown());
    return image.decode();
  }

  function drawControls(state, first) {
    const { say: text, next, nextTo, spots } = states[state];
    frame.querySelectorAll(".spot").forEach((spot) => spot.remove());
    spots.forEach(({ box: [x, y, width, height], label, to }, index) => {
      const spot = document.createElement("button");
      spot.type = "button";
      spot.className = first && index === 0 ? "spot hint" : "spot";
      spot.setAttribute("aria-label", label);
      spot.style.cssText = `left:${x / size[0] * 100}%;top:${y / size[1] * 100}%;width:${width / size[0] * 100}%;height:${height / size[1] * 100}%`;
      spot.addEventListener("click", () => go(to, "spot"));
      frame.append(spot);
    });
    say.textContent = text;
    if (next) {
      // Easier to hit than the small button in the picture, above all on a phone
      const button = document.createElement("button");
      button.type = "button";
      button.textContent = next;
      button.addEventListener("click", () => go(nextTo ?? spots[0].to, "say"));
      say.append(button);
    }
  }

  async function go(state, from) {
    const turn = ++latest;
    try {
      await load(state);
    } catch {
      // Offline or blocked: the picture stays as it is
      return;
    }
    if (turn !== latest) {
      return;
    }
    const visible = images[shown()];
    if (!calm.matches) {
      const old = visible.cloneNode();
      old.classList.add("fading");
      old.alt = "";
      visible.after(old);
      old.animate([{ opacity: 1 }, { opacity: 0 }], { duration: 220, easing: "ease-out" }).finished.finally(() => old.remove());
    }
    images.forEach((image, index) => {
      if (state === 0 && originals[index]) {
        image.setAttribute("srcset", originals[index]);
      } else {
        image.removeAttribute("srcset");
      }
      image.src = source(state, index);
    });
    drawControls(state, false);
    // The pressed button is gone, so the keyboard goes on with the one that took its place
    (from === "say" ? say.querySelector("button") : frame.querySelector(".spot"))?.focus({ preventScroll: true });
    if (shot.scrollWidth > shot.clientWidth) {
      const [x, , width] = states[state].spots[0].box;
      const center = (states[state].center ?? x + width / 2) / size[0] * frame.offsetWidth;
      shot.scrollTo({ left: center - shot.clientWidth / 2, behavior: calm.matches ? "auto" : "smooth" });
    }
    prepare(state);
  }

  function prepare(state) {
    for (const { to } of states[state].spots) {
      load(to).catch(() => {
        // Only a head start; the click tries again
      });
    }
  }

  drawControls(0, false);
  whenSeen(frame, () => {
    drawControls(0, true);
    prepare(0);
  });
}

document.querySelectorAll("[data-live]").forEach(startLive);

/* ---------- Image comparison ---------- */

const slider = $("#slider");
let sweep;
slider.querySelector("input").addEventListener("input", (event) => {
  sweep?.cancel();
  slider.style.setProperty("--at", `${event.target.value}%`);
});
// Shows once that the divider moves
if (!calm.matches) {
  whenSeen(slider, () => {
    sweep = slider.animate({ "--at": ["50%", "28%", "68%", "50%"] }, { duration: 2200, delay: 300, easing: "ease-in-out" });
  }, 0.6);
}

/* ---------- Pictures come in once ---------- */

if (!calm.matches) {
  for (const shot of document.querySelectorAll("section:not(.hero) .shot")) {
    if (shot.getBoundingClientRect().top > innerHeight) {
      shot.classList.add("wait");
      whenSeen(shot, () => {
        shot.classList.add("come");
        shot.classList.remove("wait");
      }, 0.05);
    }
  }
}

/* ---------- Copy ---------- */

for (const button of document.querySelectorAll("[data-copy]")) {
  button.addEventListener("click", async () => {
    const source = document.getElementById(button.dataset.copy);
    try {
      await navigator.clipboard.writeText(source.textContent);
      button.textContent = WORDS.copied;
    } catch {
      // Clipboard access can be denied; select the text so that it can be copied by hand
      getSelection().selectAllChildren(source);
      button.textContent = WORDS.selected;
    }
  });
}

/* ---------- Download for this system ---------- */

const system = detectSystem(navigator.userAgent, navigator.maxTouchPoints);
if (system) {
  const [label, note] = WORDS[system];
  $("#download-main").href = $(`[data-os="${system}"] a`).href;
  $("#download-main").textContent = label;
  $("#download-note").textContent = note;
} else if (isHandheld(navigator.userAgent, navigator.maxTouchPoints)) {
  // Most links from social media are opened on a phone, where there is nothing to install
  const [label, note] = WORDS.handheld;
  const main = $("#download-main");
  const url = new URL(language === "en" ? "/en/" : "/", location.href).href;
  main.textContent = label;
  $("#download-note").textContent = note;
  main.addEventListener("click", async (event) => {
    event.preventDefault();
    if (navigator.share) {
      try {
        await navigator.share({ title: document.title, url });
        return;
      } catch (error) {
        if (error.name === "AbortError") {
          return;
        }
        // Some browsers inside other apps refuse to share; copying may still work
      }
    }
    try {
      await navigator.clipboard.writeText(url);
      $("#download-note").textContent = WORDS.sent;
    } catch {
      // Neither is allowed here. The note already gives the address
      getSelection().selectAllChildren($("#download-note"));
    }
  });
}
