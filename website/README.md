# GitXium 官网

线上地址：<https://gitxium.vanjay.cn>。纯静态页面，没有构建步骤。

## 本地预览

```bash
python3 -m http.server 8765 --directory website
```

## 测试

首屏提交图的逻辑在 `graph.js`，不依赖页面：

```bash
node --test website/tests/graph.test.mjs
```

## 改动时注意

- 只写已发布版本里有的功能。发新版时同步改 `index.html` 和 `app.js` 里的版本号、下载链接与文件大小。
- 改了 `h1`～`h3` 的文字，要重新生成标题字体，否则缺字会回退到系统字体：`website/tools/subset_font.py <ResourceHanRoundedCN-Heavy.ttf>`。
- `appearance.js` 由 `website/tools/gen_appearance.py` 从应用的主题和语言文件生成，不要手改。
- 截图来自 `docs/screenshots`，用 `cwebp -q 84` 转为 900 和 1800 像素宽两份。
- 资源地址里的 `?v=dev` 在部署时换成内容哈希，避免浏览器用旧缓存。

## 部署

```bash
scripts/deploy_website.sh
```

脚本先跑测试，再把文件同步到服务器的 `/data/gitxium-website`，由 Gately 的静态站点 `gitxium-vanjay-cn` 提供服务。目标可用 `GITXIUM_SITE_HOST`、`GITXIUM_SITE_PORT`、`GITXIUM_SITE_DIR` 覆盖。
