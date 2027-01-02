# 下个预览版 · Next preview

## macOS 升级与 MCP 身份

DoTools 目前使用临时签名，升级后 macOS 可能再次要求授权访问钥匙串。请先核实安装包来源和应用路径。只在确认请求来自可信的 DoTools 时允许访问。正式签名与公证由 [#51](https://github.com/liangmang-ai/dotools/issues/51) 跟进。

MCP 在第一次工具调用或资源读取时才访问凭据。若拒绝访问或等待超过 8 秒，客户端仍能连接并列出工具。失败的请求不会提交给宿主，也不会改用临时身份。系统授权窗口可能仍然打开。解锁钥匙串、核实请求并允许访问后，重启 AI 客户端。

打开 **设置**，点击对应客户端的 **检查凭据**。检查可能触发系统授权，只读取当前状态。尚未使用过的身份可能显示「尚无凭据」。重新点击可复查。

## macOS upgrades and MCP identity

The current app uses an ad-hoc signature. macOS may ask for Keychain access again after an upgrade. Verify the download source and installed app path before allowing a request from DoTools. Developer ID signing and notarization are tracked in [#51](https://github.com/liangmang-ai/dotools/issues/51).

MCP first accesses credentials when a tool or resource is requested. If access is denied or takes longer than eight seconds, the client can still connect and list tools. The failed request never reaches the host or falls back to a temporary identity. The system prompt may remain open. Unlock Keychain, verify the prompt, allow access and restart your AI client.

In **Settings**, choose **Check credential** beside the client. This read-only check may prompt for permission. A new identity may show “No credential yet” until first use. Click again to recheck.
