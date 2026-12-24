# 安全策略

**Reporting in English:** please report vulnerabilities privately through GitHub ("Security" → "Report a vulnerability"), not in a public issue.

## 报告漏洞

请不要在公开 Issue 里描述漏洞细节。到仓库的 **Security → Report a vulnerability** 私下提交，附上版本、操作系统、复现步骤和影响。若页面上没有该入口，请开一个只请求私下联系方式、不含任何细节的 Issue。

本项目由志愿者维护，会尽力尽快回复，但不承诺固定时限。

## 支持的版本

0.1 尚未发布。发布后只对最新版本提供安全修复。

## 重点关注的问题

- 打开不受信任的仓库时执行了意料之外的命令。
- 文件名、引用名或远端内容被当作命令参数解释。
- 凭据或密钥出现在日志、快照、AI 请求中。
- 撤销或快照导致数据丢失。
- MCP / CLI 绕过危险操作的确认。

GitXium 调用系统 git，仓库自带的钩子和配置按 git 本身的规则生效；git 自身的漏洞请报告给 git 项目。

## 下载校验

请只从本仓库的 Releases 页面下载，并核对 `SHA256SUMS.txt`。
