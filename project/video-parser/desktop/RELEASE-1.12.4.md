# 跑量影链工坊 1.12.4

为软件自动升级接入零成本国内直连镜像渠道（国内不开 VPN 也能检查并下载更新）：

- **国内加速更新渠道**：发布流水线自动额外生成签名一致的 `paoliang-latest-cn.json`（`edgeone.gh-proxy.com`）与 `paoliang-latest-cn-fallback.json`（`gh-proxy.com`），与官方 `paoliang-latest.json` 并存；安装包本身仍强制通过内置 Minisign 公钥验签，第三方镜像无法篡改内容。
- **多端点顺序兜底**：`endpoints` 按 `edgeone.gh-proxy.com` → `gh-proxy.com` → 官方 `github.com` 依次检测，国内直连无需等待 GitHub 30 秒超时即可秒级响应并拉取安装包。
- **代理异常自动回退直连**：若本机配置了本地代理（如公司 VPN `17892`）但当前未启动 VPN，`checkApplicationUpdate` 失败后自动回退直连检测与下载；已开启代理时也支持通过代理访问上述渠道。

保留现有配置、任务记录与已下载模型；独立旧版更新通道保持分离。

详细校验记录见仓库 `qa/release-1.12.4.md`。
