# 跑量影链工坊 1.12.2 修复验证记录

日期：2026-12-18
范围：修复语音/翻译模型下载未走代理与无超时问题、海外 AI 接口代理路由、模型弹窗错误直显与翻译下载取消按钮、直播报错残留文案清理。

## 自动化回归与构建

- 前端单测（`npm test`）：75/75 通过（含 `upgrade-compatibility.test.ts` 1.12.2 版本同步校验）。
- 运行库校验测试（`npm run test:runtime`）：4/4 通过。
- 前端类型检查与构建（`tsc --noEmit && vite build`）：通过。
- Rust 原生回归（`cargo test --locked --lib`）：包含新增 `ai_client_skips_proxy_for_local_and_domestic_endpoints` 与原有 `network::tests`，由标签发布 CI 全量执行验证。
- 官方运行库、插件与安全审计：延续 `yt-dlp 2026.12.12`、`FFmpeg N-129999-g28c10b376f`、`Deno 2.9.8`、`whisper.cpp 1.9.5 (b5454)`，由发布 CI 全量校验。
