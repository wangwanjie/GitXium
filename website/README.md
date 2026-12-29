# GitXium 官网

线上地址：<https://gitxium.vanjay.cn>（中文）和 <https://gitxium.vanjay.cn/en/>（英文）。纯静态页面，没有构建步骤。

## 本地预览

```bash
python3 -m http.server 8765 --directory website
```

## 测试

检查系统识别、本地文件、锚点、下载版本号、可点截图的每一步，以及中英文页面结构一致：

```bash
node --test website/tests/site.test.mjs
```

## 外观和语言

两者默认都跟随系统，访客的选择存在 `localStorage`。`start.js` 在页面绘制前执行：套用外观，语言不符时转到另一页。系统首选语言是中文就显示中文，其他语言一律显示英文。搜索引擎不跳转，两页都能被收录。

## 设计

以真实界面为主，版式朴素：系统字体，正文 16px，颜色取自应用图标：石墨蓝、米白和陶土橙，陶土橙只用于链接、按钮和提示框。图标更换后，把 `assets/icon` 里的 `icon.svg`、`png/256.png`、`gitxium.ico` 复制过来，并更新 `og.png`、`og-en.png` 上的标志。不加装饰图形和大色块。动画只用来说明功能：可点的截图、滑动的选中块、图片对比，以及截图出现时的一次淡入。系统设为减少动态效果时全部关闭。

首屏和「解决冲突」的截图可以点。每一步都是应用执行后的真实画面，按钮位置和说明写在 `live.js`，坐标以截图的点为单位。重截后若界面有变，要同步改坐标。

## 改动时注意

- 只写已发布版本里有的功能。发新版时同步改 `index.html`、`en/index.html` 和 `app.js` 里的版本号、下载链接与文件大小。
- 中英文两页要一起改，测试会比对段落、下载和图片。
- 截图放在 `assets/shots/zh` 和 `assets/shots/en`，用 `gitxium-app` 的 `driver` 特性在演示仓库上截取 2560 像素原图，按两倍屏裁出正在讲的部分，存为 WebP（质量 86）。整窗截图另存一份 1280 像素宽的 `-1x`。每张都要有浅色和深色两份。
- 介绍视频是 `assets/shots/<语言>/intro.mp4`（1280×720，约 88 秒，画面里带文字），封面是同名的 `intro.webp`。只有点播放才下载。视频里的数字和界面随版本变化时要重做，时长变了要同步改页面文字和结构化数据。
- 在手机上，首屏按钮改为「把网址发到电脑」：能分享就调系统分享，不能就复制网址。
- 「16 套主题」用 `theme-<主题>.webp`，每种语言 16 张，1920×930，同一个演示仓库只换主题。README 里的主题拼图 `themes.webp` 和撤销动图 `undo.webp` 由这些图和 `history-0` 到 `history-5` 合成，重截后要一起更新。
- 资源地址里的 `?v=dev` 在部署时换成内容哈希，避免浏览器用旧缓存。

## 部署

```bash
scripts/deploy_website.sh
```

脚本先跑测试，再把文件同步到服务器的 `/data/gitxium-website`，由 Gately 的静态站点 `gitxium-vanjay-cn` 提供服务。目标可用 `GITXIUM_SITE_HOST`、`GITXIUM_SITE_PORT`、`GITXIUM_SITE_DIR` 覆盖。
