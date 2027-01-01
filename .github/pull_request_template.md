<!--
中文或英文都可以。较大的改动请先开 Issue 讨论，要点见 CONTRIBUTING.md。
Chinese or English, whichever you prefer. Please discuss larger changes in an issue first; see CONTRIBUTING.md.
-->

## 改了什么，为什么 / What and why

<!-- 有对应的 Issue 请写 Closes #编号 / Write "Closes #number" if there is an issue -->

## 怎么验证的 / How it was tested

<!-- 跑过哪些测试，在哪个系统上试过；没验证的部分也请写明 / Tests you ran and systems you tried it on, and what you did not check -->

## 截图 / Screenshots

<!-- 界面有变化时附上前后对比，没有就删掉这一节 / Before and after if the interface changes, otherwise remove this section -->

## 检查 / Checklist

<!-- 不适用的项请删掉 / Remove what does not apply -->

- [ ] `scripts/check.sh` 通过 / passes
- [ ] 新增或修改的行为有测试 / New or changed behaviour has tests
- [ ] 会改变仓库的操作经过 `Repository::mutate`，可以撤销 / Anything that changes a repository goes through `Repository::mutate` and can be undone
- [ ] 界面文字已加到四种语言，颜色取自主题 / Interface texts exist in all four languages, and colors come from the theme
- [ ] 用户能感觉到的变化已写进 `CHANGELOG.md` 的 `[Unreleased]` / Changes users will notice are under `[Unreleased]` in `CHANGELOG.md`
- [ ] 代码注释和提交信息是英文，没有署名或生成说明 / Code comments and commit messages are in English, without credits or "generated with" notes
