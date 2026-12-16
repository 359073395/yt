# 跑量影链工坊 1.12.1 维护发布验证记录

日期：2026-12-16
范围：代理兼容优化（公司 VPN `17892` / 简写端口 / 真实报错诊断）、`yt-dlp 2026.12.12` 与 `FFmpeg N-129999-g28c10b376f` 更新、依赖安全修复与签名发布。

## 自动化回归与安全审计

- 前端单测（`npm test`）：75/75 通过（含 `upgrade-compatibility.test.ts` 版本一致性校验与 `NetworkPanel.test.tsx`）。
- 运行库下载校验测试（`npm run test:runtime`）：4/4 通过。
- 前端构建检查（`tsc --noEmit && vite build`）：通过。
- Rust 原生回归（`cargo test --locked --lib`）：包含 `network::tests::accepts_only_loopback_http_ports` 与 `network::tests::reports_unreachable_local_proxy_port`，通过 CI 运行验证（先行 CI `49789921150` 全通过，正式标签 CI 将针对 `1.12.1` 源码再次全量执行）。
- 官方运行库与插件检查：`prepare-runtime.mjs` 使用 `tar.exe` 解压，SHA-256 校验 `yt-dlp 2026.12.12`、`FFmpeg N-129999-g28c10b376f`、`Deno 2.9.8`、`whisper.cpp 1.9.5 (b5454)`，并通过 `qa/test_tiktok_live_plugin.py` 与 `qa/test_douyin_plugin.py`。
- 依赖安全审计：`npm audit --omit=dev` 0 漏洞；`scripts/audit-native.py` Windows 目标 0 阻断安全通告。

## 代理实机连通验证

- 跑量众创 VPN（`CompanyVPN v1.4.2`）开启「仅端口共存模式」后，`127.0.0.1:17892` 正常监听，且不修改 Windows 系统代理（`ProxyEnable = 0x0`），与 `v2rayN`（`127.0.0.1:10808`）共存无冲突。
- 通过 `http://127.0.0.1:17892` 实测访问 `https://www.tiktok.com/` 返回 `HTTP 200`（`618 ms`），并通过 `yt-dlp.exe 2026.12.12 --proxy http://127.0.0.1:17892` 验证内置插件 `yinglian_flv_1` 与 `yinglian_web_detail_1` 加载正常。
