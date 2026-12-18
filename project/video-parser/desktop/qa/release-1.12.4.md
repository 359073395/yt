# 跑量影链工坊 1.12.4 国内自动更新渠道验证记录

日期：2026-12-18
范围：为 Tauri 自动更新接入零成本国内直连镜像清单与双通道构建（`edgeone.gh-proxy.com` / `gh-proxy.com` / `github.com`），并在代理不可用时支持直连回退。

## 实测与自动化校验

- 实机无代理直连测试（`UseProxy = false`，针对 `1.12.3` Release 资产）：
  - `https://edgeone.gh-proxy.com/https://github.com/359073395/yt/releases/latest/download/paoliang-latest.json` → `200`（有效 JSON），`.exe` 流式直连测速约 `2.03 MB/s`。
  - `https://gh-proxy.com/https://github.com/359073395/yt/releases/latest/download/paoliang-latest.json` → `200`（有效 JSON），`.exe` 下载校验 `114960185` 字节（约 `0.26 MB/s`）。
- 实机代理通道测试（`127.0.0.1:10808`）：以上两个加速清单均返回 `200`。
- 前端单测（`npm test`）：全量通过（含 `update-channel.test.ts` 镜像前缀测试、`updater.test.ts` 代理失败回退直连测试、`upgrade-compatibility.test.ts` 1.12.4 版本与多端点同步校验）。
- 运行库校验测试（`npm run test:runtime`）：4/4 通过。
- 前端类型检查与构建（`npm run build:web`）：通过。
