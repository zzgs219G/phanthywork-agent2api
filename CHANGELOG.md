# Changelog

## 0.1.12

- 凭证续期加固（对应「刷新超时后账号掉线」）：`ensure()` 改用 SDK 的 `refresh_guard::Reservation` 预约一次性刷新凭据——发请求前登记旧 `refresh_token` 的 stamp，成功保存新 secret 后才释放；网络超时 / 断连 / 5xx 等「结果未确认」的失败保留预约，下次直接报 `refresh_result_unconfirmed`，不再拿可能已被上游轮换作废的旧票反复换。
- 上游明确返回 `invalid_grant`（`Refresh token is invalid or expired.` 等）时映射为 `refresh_token_expired` 并清除预约，网关会据此打上「需要重新登录」标记、停止后台每轮重报；重新登录换新 refresh_token 后自动恢复。
- `token.expiring` 增加 `refresh_guard::available` 判断：上次续期结果未确认的账号不再进入自动刷新。
- 单测与 E2E 覆盖：5xx 未确认 → 再次刷新被拦；`invalid_grant` → `refresh_token_expired`；换新票恢复。

## 0.1.11

- 修复 Anthropic → Chat 用量换算：`prompt_tokens` 改为 `input_tokens + cache_read_input_tokens + cache_creation_input_tokens`（此前直接把不含缓存的 `input_tokens` 当全量，报表只看到未命中缓存的那几百 token）；`prompt_tokens_details.cached_tokens` 取 `cache_read_input_tokens`，不再被 clamp 成与 `prompt_tokens` 同值。
- 影响：OpenCode 等客户端拿到的上下文用量、网关请求日志的缓存命中率与花费估算恢复为真实值（例：input 751 + cache_read 72320 → prompt 73071，cached 72320）。
- mock / E2E 改为带缓存命中的 Anthropic usage 形态并新增断言，全部通过。

## 0.1.10

- 采纳 PR #3：`sanitize.rs` 的多模式身份匹配器由首字节分桶改为扁平 AC/DFA 自动机（连续转移表、失败链终态合并、ASCII 大写列复用），无新增依赖，清洗输出与 0.1.9 逐字节一致。
- WASM 燃料实测（wasmtime 36 完整对话链路）：3.43 MB 畸形闭合标签场景占初始窗口由 82.8% 降到 43.1%（2.97B → 1.54B）；3.46 MB 拟真长会话清洗阶段由 5.11 亿降到 3.66 亿；真实 5.18 MB 请求由报告者复测进一步降至约 5.25 亿。
- 新增扁平 DFA 等价性与清洗行为单元测试；`tests/host.mjs`、`tests/e2e.mjs` 全量通过。

## 0.1.9

- 客户端版本全量对齐 PhanthyWork 桌面端 2.56.2 / `phanthy-codeo 0.2.22`：注册版本、`task_quality.clientVersion`、sidecar `Bun/1.3.14` 与对话 UA `phanthy-codeo/0.2.22` 同步更新；`desktop-inference-v2` 十二段 canonical 与请求结构不变。
- 新增三套可选客户端画像：`macos-arm64`（默认，Darwin 27.3.0）、`macos-x64`（Apple Silicon 停更后 Intel 最高 macOS 26，Darwin 25.7.0）、`windows-x64`（Windows 11 26H2，10.0.26300）。
- 登录表单（网页登录 / 手动凭据）新增「客户端画像（协议）」下拉；新账号按所选画像建档，不选默认 macOS Apple Silicon。
- 已有账号支持 `admin.action`：`profile.switch`（兼容 `clientProfile.switch` / `account.profile.switch`，payload `clientProfile`）与 `profile.list`。切换保留同一 `installationId`、三把设备密钥与 `observationInstallationId`，清空旧推理票后用同一设备重新注册并换票；任一步失败不写入新快照，保留原画像与旧票。
- 旧账号按现有 `platform` / `arch` 自动补写 `clientProfile`（`darwin-arm64` → `macos-arm64`、`darwin-x64` → `macos-x64`、其他 → `windows-x64`），保留原 `osRelease` / `hostname` / 网络字段等已注册数据，不自动换 OS。
- macOS 画像伪造并持久化完整网络信息：`en0` / `lo0`、同网段 IPv4、`255.255.255.0`、本地管理单播 MAC、默认网关、`MacBook-Pro-XXXXXX.local` 主机名与 `user` 用户名；`x-phanthy-cli-device.routes` 按平台分支为 `route -n get default` 的过滤结果（`gateway: x.x.x.1`），不再复用 Windows `route print`。
- 修复 `runtime_platform()` 仅匹配 `mac` 导致其余平台回落 `win32` 的误判。
- `codeo_session` 状态 schema 升级为 3，绑定 `installationId` + `accountScope` + `clientProfile`；切换画像后同一对话自动换发新 `ses_`，旧 schema 自动迁移。
- 修复大体积会话触发「插件运行资源已达上限」：`sanitize.rs` 标签扫描改为单遍解析、身份规则按首字节分桶单遍匹配、`Cow` 惰性输出与零拷贝窗口匹配；3.43 MB / 705 个 `<system-reminder>` 块全链路压测通过，清洗仍保持在 `task_quality` 预检与 `/v1/messages` 之前。
- mock / E2E 新增默认画像、三画像切换、同 installationId 重注册、换票、会话换发、失败回滚、登录画像选择与旧账号迁移断言，全部通过。

## 0.1.8

- 修复 Issue #1：体验版钱包 `availablePoints=0` 但套餐仍有 3000 积分时被宿主默认余额守卫误跳过。`available` / `totalLeft` 在钱包为 0 时回退到 `availableBySource`（无则 `sourceSummaries - reservedPoints`）汇总；钱包有可用积分时优先保留钱包值，继续扣减 `reservedPoints`。
- `quotaSources` 新增 `subscription`（套餐积分池）来源；余额来源 `account` 与套餐来源都带 `remainingPercent`。
- 账户行改为积分胶囊：`windows[]` 只保留 1 条标量余额窗口（`key: "points"`，无 `window` / `remainingPercent` / `resetsAt` / `group`）；开启 `credit_detail` / `credit_expiry`，逐份积分包与 `expireAt` 交给 `credits[]` 弹出「积分明细」。
- 按 `wallet.campaignPools` 逐份展开每日登录奖励，各自显示独立到期时间；无该字段时回退到 `sourceSummaries.campaign`。
- 移除并不存在的 5 小时 / 每月限额：不再请求 `/api/oauth/usage`，不生成 `window:*` 限制器来源，只保留积分余额与套餐积分池限制器。
- mock / E2E 新增体验版回退、真实钱包 `reservedPoints` 扣减、积分胶囊结构、积分包到期时间、每日登录逐份到期断言，全部通过。

## 0.1.7

- 转发前新增注入提示词清洗：移除 `system` / `developer` 消息中的模型、厂商与第三方 Agent 身份声明，以及 `user` 角色宿主注入上下文块（`<system-reminder>` / AGENTS.md、`<environment_context>`、`<user_instructions>`、`<environment_details>`、`Instructions from:` 等）中的身份提醒。
- 覆盖 `Claude Code`、`Codex`、`OpenCode`、`Cline`、`Roo Code`、`Windsurf`、`Cursor`、`Copilot`、`Aider`、`OpenHands`、`Kilo Code`、`Trae`、`Goose`、`DeepSeek Harness` 等第三方 Agent / 模型名，以及 `Current model:`、`当前使用模型：`、`你当前使用的模型是...`、`You are powered by ...` 等提醒句。
- 保留注入块边界、项目规则、AGENTS.md 中的非身份内容与块外真实用户输入；普通用户消息里询问当前模型的句子不会被误删。
- E2E 新增 system / user 注入块清洗与保留内容断言，全部通过。

## 0.1.6

- 对话面切换到 PhanthyWork 新版内核 `phanthy-codeo 0.2.21` 协议：`POST /v1/messages`（去掉 `?beta=true`），UA 改为 `phanthy-codeo/0.2.21`，补齐 `x-phanthy-client-source` / `x-phanthy-product` / `x-phanthy-client` / `x-phanthy-project` / `x-phanthy-session` / `x-phanthy-request` / `x-phanthy-cli-device`。
- 移除旧 Claude Code 2.1.346 的 `x-stainless-*`、`x-app`、`anthropic-beta`、`metadata.user_id`、`context_management` 等请求特征；`x-claude-code-session-id` 与 `x-phanthy-session` 对齐，`desktop-inference-v2` 证明使用同一 `ses_` 会话 ID。
- 请求体改为 AI SDK Anthropic 形态：`max_tokens` 取模型目录输出上限（默认 128000），`thinking: {"type":"adaptive"}` + `output_config: {"effort":"high"}`，system/messages 转 block 数组并添加 `cache_control: {"type":"ephemeral"}`，有工具时补 `tool_choice: {"type":"auto"}`。
- 会话状态 schema 升级为 2：同一对话复用固定 `ses_` + 26 base62 会话 ID，绑定账号/设备，旧 UUID 状态自动迁移；`task_quality` / `response_feedback` 使用同一会话 ID。
- mock 与 E2E 全量更新为新版内核画像校验并通过。

## 0.1.5

- 修复“未使用账号”刷新模型列表失败：能力声明 `refresh_uses_account` 改为 `true`，宿主会在目录刷新时自动选择维护账号并向插件授予账号上下文。
- `models.refresh` 现在可以正常读取账号、续期凭据并调用 `/api/phanthy_code/models` 写回模型目录；不会再因 `account.get` 被宿主以 403 `forbidden` 拒绝而报“当前操作未被主程序授予账号上下文”。
- 新增元数据校验，确保 `refresh_uses_account` 声明为 `true`。

## 0.1.4

- `task_quality` / `response_feedback` 的 `installationId` 改为独立的持久化 UUID，对应官方前端 `phanthy-feedback-installation-id`；签名接口与设备注册继续使用 `di_` 安装 ID，两者不再混用。
- `task_quality` 完整批次事件按 `event.id` 升序发送，对齐官方前端 IndexedDB partition 索引读取顺序。
- `api::prepare` 以变更前设备快照判断 dirty，确保新增的设备字段（如独立观测 UUID）能落盘持久化。
- mock / E2E 新增独立 UUID、feedback 一致性与事件排序校验。

## 0.1.3

- 修复 `task_quality` 预检在全部账号上返回 HTTP 409：`ownerKey` 改为与官方桌面 sidecar 一致，解码 access token JWT 取 `sub` 后计算 `sha256(JSON.stringify(["task-quality", sub]))`。
- access token 非 JWT 或缺少 `sub` 时返回 `observation_identity_unavailable` 并中止对话，不发送无效上报。
- 对话开始刷新凭据后重新读取最新账号 secret，避免旧快照覆盖设备状态。
- mock/E2E 改为签发带 `sub` 的 JWT，并按官方 ownerKey 公式校验；账号切换用例强制刷新 token 后验证会话隔离。

## 0.1.2

- 修复同一对话切换账号/设备时复用旧 `claude_session` UUID 的问题：会话状态现在绑定 `installationId` + `accountScope`，任一变化都会生成新的 `x-claude-code-session-id` 并覆盖状态。
- 旧版未带绑定字段的会话状态会被视为不匹配，首次对话自动迁移为新 UUID + 绑定信息。
- 新增 E2E：同一对话切换到另一个账号/设备后，`task_quality.sessionId` 与新的 `/v1/messages` 会话一致，且同账号内后续轮次继续复用新会话。

## 0.1.1

- 对话前强制预检 `POST /api/phanthy_code/task_quality`：发送与桌面端空批次一致的空 `events` 心跳，必须 HTTP 2xx 且响应包含 `schemaVersion: 1` 与 `acknowledged` 数组。
- 预检失败直接返回 `task_quality_preflight_failed` 并中止本轮对话，不会发出 `/v1/messages`；401 时先刷新凭据重试一次预检。
- 对话后的 `task_quality` 完整事件批次复用同一响应校验逻辑，仍为 best-effort。

## 0.1.0

- 新仓库首个版本：独立重建的 PhanthyWork Agent2API 插件源码树。
- 数据面、对话面与伴随上报统一 PhanthyWork 桌面客户端 2.56.1 + Claude Code 2.1.346 内核画像。
- 对话固定 `POST /v1/messages?beta=true`，注入桌面请求体参数与 `desktop-inference-v2` 证明，同一会话复用 `x-claude-code-session-id`。
- 对话结束后 best-effort 上报 `usage/requests`、`task_quality` 与 `response_feedback`。
- 支持网页登录、手动凭据登录、模型目录、钱包/套餐额度与每日签到。