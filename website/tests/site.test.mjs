import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { test } from "node:test";
import { runInNewContext } from "node:vm";
import { LIVE } from "../live.js";
import { detectSystem, isHandheld } from "../system.js";

const root = new URL("../", import.meta.url);
const read = (file) => readFileSync(new URL(file, root), "utf8");
const script = read("app.js");
const pages = { zh: "index.html", en: "en/index.html" };
const all = (text, pattern) => [...text.matchAll(pattern)].map((match) => match[1]);

test("desktop systems get their own download", () => {
  assert.equal(detectSystem("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)"), "mac");
  assert.equal(detectSystem("Mozilla/5.0 (Windows NT 10.0; Win64; x64)"), "windows");
  assert.equal(detectSystem("Mozilla/5.0 (X11; Linux x86_64)"), "linux");
});

test("phones, tablets and unknown systems get no download", () => {
  assert.equal(detectSystem("Mozilla/5.0 (Linux; Android 15; Pixel 9)"), null);
  assert.equal(detectSystem("Mozilla/5.0 (iPhone; CPU iPhone OS 19_0 like Mac OS X)"), null);
  assert.equal(detectSystem("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)", 5), null);
  assert.equal(detectSystem(""), null);
});

test("only phones and tablets are offered to send the link on", () => {
  assert.ok(isHandheld("Mozilla/5.0 (Linux; Android 15; Pixel 9)"));
  assert.ok(isHandheld("Mozilla/5.0 (iPhone; CPU iPhone OS 19_0 like Mac OS X)"));
  assert.ok(isHandheld("Mozilla/5.0 (Phone; OpenHarmony 5.0) ArkWeb/4.1"));
  assert.ok(isHandheld("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)", 5));
  assert.ok(!isHandheld("Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)"));
  assert.ok(!isHandheld("Mozilla/5.0 (Windows NT 10.0; Win64; x64)", 10));
  assert.ok(!isHandheld("Mozilla/5.0 (X11; Linux x86_64)"));
  assert.ok(!isHandheld(""));
});

/** Runs start.js as a browser would and tells where it goes and what it sets. */
function start({ page = "zh", languages = ["zh-CN"], stored = {}, query = "", agent = "Mozilla/5.0", blocked = false }) {
  const documentElement = { lang: page === "en" ? "en" : "zh-CN", dataset: {} };
  const href = `https://gitxium.vanjay.cn/${page === "en" ? "en/" : ""}${query}`;
  const { search, hash } = new URL(href);
  let went = null;
  const location = { href, search, hash, replace: (target) => {
    went = target.replace("https://gitxium.vanjay.cn", "");
  } };
  const localStorage = { getItem: (key) => {
    if (blocked) {
      throw new Error("blocked");
    }
    return stored[key] ?? null;
  } };
  runInNewContext(read("start.js"), { document: { documentElement }, location, localStorage, navigator: { languages, language: languages[0], userAgent: agent }, URL, URLSearchParams });
  return { went, ...documentElement.dataset };
}

test("appearance and language follow the system by default", () => {
  assert.deepEqual(start({}), { went: null, language: "system" });
  assert.deepEqual(start({ languages: ["en-US", "zh-CN"] }), { went: "/en/", language: "system" });
  assert.equal(start({ languages: ["ja"] }).went, "/en/");
  assert.equal(start({ page: "en", languages: ["zh-Hant-TW"] }).went, "/");
  assert.equal(start({ page: "en", languages: ["en-GB"] }).went, null);
  assert.equal(start({ blocked: true, languages: ["en"] }).went, "/en/");
});

test("a choice wins over the system, and the section is kept", () => {
  assert.deepEqual(start({ languages: ["en"], stored: { "gitxium-language": "zh", "gitxium-theme": "dark" } }), { went: null, language: "zh", theme: "dark" });
  assert.equal(start({ stored: { "gitxium-language": "en" }, query: "#agent" }).went, "/en/#agent");
  assert.equal(start({ stored: { "gitxium-language": "system", "gitxium-theme": "system" } }).theme, undefined);
  assert.equal(start({ blocked: true, query: "?lang=en" }).went, "/en/?lang=en");
  assert.equal(start({ page: "en", blocked: true, query: "?lang=en" }).went, null);
  assert.equal(start({ stored: { "gitxium-language": "nonsense" } }).language, "system");
});

test("search engines stay on the page they ask for", () => {
  assert.equal(start({ languages: ["en-US"], agent: "Mozilla/5.0 (compatible; Googlebot/2.1)" }).went, null);
});

for (const [language, file] of Object.entries(pages)) {
  const page = read(file);

  test(`${language}: every local file of the page exists`, () => {
    const files = all(page, /(?:src|href)="([^"#:]+)"/g);
    const sets = all(page, /srcset="([^"]+)"/g).flatMap((set) => set.split(",").map((part) => part.trim().split(" ")[0]));
    assert.ok(files.length > 10);
    for (const name of [...files, ...sets]) {
      const url = new URL(name.split("?")[0], new URL(file, root));
      assert.ok(existsSync(url.href.endsWith("/") ? new URL("index.html", url) : url), name);
    }
  });

  test(`${language}: anchors and ids used by the script are on the page`, () => {
    const ids = all(page, / id="([^"]+)"/g);
    assert.equal(new Set(ids).size, ids.length);
    for (const id of [...all(page, /href="#([^"]+)"/g), ...all(script, /\$\("#([\w-]+)/g)]) {
      assert.ok(ids.includes(id), id);
    }
  });

  test(`${language}: the video is in the language of the page and loads only when it is played`, () => {
    const [tag] = page.match(/<video[^>]*>/);
    assert.ok(tag.includes('preload="none"') && tag.includes(" controls") && tag.includes("aria-label="));
    const files = all(tag, /(?:src|poster)="([^"]+)"/g);
    assert.equal(files.length, 2);
    for (const name of files) {
      assert.ok(name.includes(`shots/${language}/intro.`), name);
      assert.ok(existsSync(new URL(name.split("?")[0], new URL(file, root))), name);
    }
    const about = JSON.parse(all(page, /<script type="application\/ld\+json">([\s\S]*?)<\/script>/g)[1]);
    for (const address of [about.contentUrl, about.thumbnailUrl]) {
      assert.ok(existsSync(new URL(`.${new URL(address).pathname}`, root)), address);
    }
  });

  test(`${language}: all downloads are of the version the page names`, () => {
    const { softwareVersion } = JSON.parse(all(page, /<script type="application\/ld\+json">([\s\S]*?)<\/script>/g)[0]);
    const links = [...page.matchAll(/releases\/download\/v([\d.]+)\/GitXium_([\d.]+)_\w+\.\w+/g)];
    assert.equal(links.length, 6);
    for (const [, tag, name] of links) {
      assert.deepEqual([tag, name], [softwareVersion, softwareVersion]);
    }
    const written = all(script, /(?:版本|Version) ([\d.]+\d)/g);
    assert.equal(written.length, 6);
    assert.ok(written.every((version) => version === softwareVersion));
  });

  test(`${language}: every step of the working pictures leads to a picture`, () => {
    for (const [name, { size, states }] of Object.entries(LIVE[language])) {
      assert.ok(page.includes(`data-live="${name}"`), name);
      states.forEach((state, index) => {
        for (const look of ["light", "dark"]) {
          assert.ok(existsSync(new URL(`assets/shots/${language}/${name}-${index}-${look}.webp`, root)), `${name}-${index}-${look}`);
        }
        assert.ok(state.say && state.spots.length > 0);
        for (const { box: [x, y, width, height], label, to } of state.spots) {
          assert.ok(label && states[to], `${name} ${index}`);
          assert.ok(x >= 0 && y >= 0 && x + width <= size[0] && y + height <= size[1], `${name} ${index} ${label}`);
        }
      });
    }
  });
}

for (const [language, file] of Object.entries(pages)) {
  test(`${language}: every theme button has a picture, and the first one is shown`, () => {
    const page = read(file);
    const looks = all(page, /data-look="([^"]+)"/g);
    assert.equal(looks.length, 16);
    for (const look of looks) {
      assert.ok(existsSync(new URL(`assets/shots/${language}/theme-${look}.webp`, root)), look);
    }
    assert.ok(page.includes(`shots/${language}/theme-${looks[0]}.webp`));
    assert.deepEqual(all(page, /data-look="([^"]+)" aria-pressed="true"/g), [looks[0]]);
  });
}

test("both languages have the same sections, links and pictures", () => {
  const outline = (page) => ({
    sections: all(page, /<section class="[^"]*"(?: id="([^"]+)")?/g),
    headings: all(page, /<(h[12])>/g),
    files: all(page, /releases\/download\/([^"]+)"/g),
    pictures: all(page, /src="(?:\.\.\/)?assets\/([^"]+)"/g).map((name) => name.replace(/shots\/(?:zh|en)\//, "")),
    items: all(page, /<(li)>/g).length,
  });
  assert.deepEqual(outline(read(pages.en)), outline(read(pages.zh)));
});

test("the English page has no Chinese left, apart from the language switch", () => {
  assert.deepEqual(read(pages.en).match(/[\u4e00-\u9fff]+/g), ["中文", "中文", "中文", "中"]);
});
