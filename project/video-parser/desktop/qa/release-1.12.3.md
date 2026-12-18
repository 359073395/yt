# 跑量影链工坊 1.12.3 国内镜像双源下载验证记录

日期：2026-12-18
范围：为 `download_model`（Whisper）和 `download_translation_model`（M2M100）增加 `hf-mirror.com` 国内镜像直连与 `huggingface.co` 双源自动切换。

## 网络实测与自动化校验

- 实机无代理直连验证（`UseProxy = false` HEAD）：
  - `https://hf-mirror.com/ggerganov/whisper.cpp/resolve/main/ggml-small.bin` → `200`（`487601967` 字节）
  - `https://hf-mirror.com/Xenova/m2m100_418M/resolve/9c374f0b7aca709787cea97b047bfbbd1559d177/config.json` → `200`（`908` 字节）
  - `https://hf-mirror.com/Xenova/m2m100_418M/resolve/9c374f0b7aca709787cea97b047bfbbd1559d177/onnx/encoder_model_quantized.onnx` → `200`（`287856370` 字节）
- 前端单测（`npm test`）：全量通过（含 `upgrade-compatibility.test.ts` 1.12.3 版本同步校验）。
- 运行库校验测试（`npm run test:runtime`）：4/4 通过。
- 前端类型检查与构建（`npm run build:web`）：通过。
- Rust 原生回归（`cargo test --locked --lib`）：包含新增 `model_download_candidates_prioritize_domestic_mirror_direct_when_no_proxy` 及原有 `network::tests`，由标签发布 CI 全量执行验证。
