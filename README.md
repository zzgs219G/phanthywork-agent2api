# PhanthyWork · Agent2API 插件

把 `code.phanthy.com` 接进 [Agent2API](https://github.com/aimod-cc/Agent2API)。Rust → `wasm32-unknown-unknown`，单文件约 643 KB，纯 HTTP，不需要本机回环或 sidecar 进程。

当前版本：**0.1.13**（`pack.json` / `Cargo.toml` 同步）。

## 安装

1. 导入 `agent2api-wasm-phanthy-0.1.13-wasm32-unknown-unknown.zip`（Releases 发布后为同名资产），在 Agent2API「插件」里导入；
2. 或本地构建后导入 `dist/agent2api-wasm-phanthy-0.1.13-wasm32-unknown-unknown.zip`。

包内结构：`pack.json`、`wasm.json`、`phanthy.wasm`、`assets/logo.png`、`README.md`、`LICENSE`。

## 自定义源（可选）

在 Agent2API「插件 → 插件设置 → 插件源」里填入：

```
https://gitee.com/agentmax/agent2api-plugin-source/raw/master/catalog.json
```

该源已收录本插件（`agent2api-wasm-phanthy`，附 size 与 sha256；源内版本可能略滞后于最新 Release）。不订阅源也可以直接用 `agnetmax/phanthywork-agent2api`（GitHub 镜像）或 `agentmax/phanthywork-agent2api`（Gitee）走「从仓库安装插件」。

## 功能

| 能力 | 说明 |
|---|---|
| 网页登录 | 官方授权页 + PKCE（S256），把**地址栏整条回跳网址**粘回来即可；不声明 `login.managed` / `login.loopback`，云端网关、远程面板同样可用；表单可选客户端画像（默认 `macos-arm64`） |
| 手机号验证码登录 | 声明 `login.webview-capture.v1`，在桌面应用内置窗口打开 Phanthy 官方登录页（不跳系统浏览器）：窗口内输入手机号、完成官网弹出的腾讯滑块、提交短信验证码，宿主自动抓取 `phanthy_session` Cookie 后由插件走 OAuth + PKCE 换票入账；表单含「客户端画像（协议）」下拉（默认 `macos-arm64`） |
| 手动凭据 | 粘贴 `refresh_token` 或整个 `credentials.json` 内容；同样可选客户端画像 |
| 对话 | 纯 PhanthyWork 2.56.2 桌面端 + 新版内核 `phanthy-codeo 0.2.22`：`POST /v1/messages`，AI SDK Anthropic 请求头/请求体 + `desktop-inference-v2` 证明；所有宿主的 `system` 统一替换为官方 `phanthy-codeo` 模板（动态模型/环境/日期，单 block + ephemeral 缓存）；401 刷新一次；同一会话复用 `x-phanthy-session` / `x-claude-code-session-id`（`ses_` + 26 base62，24h TTL），新会话换新；会话绑定账号/设备/画像 |
| 伴随上报 | 对话前预检 `task_quality`（空 events 心跳，HTTP 2xx + `schemaVersion:1` + `acknowledged` 才放行）；对话结束后 best-effort 上报：`/api/oauth/usage/requests`（真实响应头 `request-id`）、`/api/phanthy_code/task_quality`（`submitted` / `request_observed`（真实 requestId 与模型）/ `execution_completed`）、`/api/phanthy_code/response_feedback` |
| 模型目录 | `GET /api/phanthy_code/models`，`phanthy/` 前缀原样保留；刷新时声明 `refresh_uses_account: true`，由宿主授予维护账号上下文 |
| 额度 | 只读钱包积分：按 `availablePoints - reservedPoints` 计算可用余额（体验版钱包为 0 时回退到 `sourceSummaries` / `availableBySource` 套餐积分），输出宿主认识的 `available` / `totalLeft` / `planLeft` / `bonusLeft`、单条积分胶囊 `windows[]`、逐份积分明细 `credits[]`（含 `expireAt`）和 `quotaSources[]` |
| 限制器 | `quotaSources` 只提供 `account`（总积分余额）与 `subscription`（套餐积分池）两个来源；Phanthy 没有 5 小时 / 每月时间窗口限额，不生成 `window:*` 来源 |
| 每日签到 | 先查账单判断今天是否已领 → `daily:<installationId>:<server_date>` 幂等领取 → 用前后账单差核对积分；`409` 视为已完成 |
| 续期 | `refresh_token` 单飞 + 锁，提前 60s；不轮换时沿用旧值 |

### 积分胶囊与积分明细

- **账户行积分胶囊**：`windows[]` 只保留 1 条单一标量余额窗口（`key: "points"`，含 `remaining` / `limit` / `total` / `display`，不带 `window` / `remainingPercent` / `resetsAt` / `group`），宿主显示为紧凑胶囊，例如 `4354 / 4500 积分`。
- **积分明细弹层**：`credits[]` 驱动原生的「积分明细」，每份积分包带剩余额度条、已用/总量和 `expireAt`（已开启 `credit_detail` / `credit_expiry`）。
- **逐份到期时间**：套餐按 `sourceSummaries.subscription` 展示；每日登录奖励按 `wallet.campaignPools` 逐份展开，各自显示独立到期时间，不再合并成一个最早到期日；老响应无 `campaignPools` 时回退到 `sourceSummaries.campaign`。
- **余额口径**：钱包 `availablePoints > 0` 时直接使用并保留 `reservedPoints` 扣减；只有钱包为 0 / 缺失（如体验版 `availablePoints=0`、套餐 `3000/3000`）才回退到 `sourceSummaries` / `availableBySource` 汇总，避免宿主默认余额守卫误跳过账号。
- **无时间窗口限额**：Phanthy 没有 5 小时 / 每月限额，不请求 `/api/oauth/usage`，`quotaSources` 只保留 `account` 与 `subscription`。

## 客户端画像（三端可选）

全部请求按 PhanthyWork 桌面端 2.56.2 + `phanthy-codeo` 0.2.22 画像发送，不采集真实宿主信息：

| 画像 ID | 平台 / 架构 | `osRelease` | 适用 |
|---|---|---|---|
| `macos-arm64`（默认） | `darwin` / `arm64` | `27.3.0` | macOS 27 Apple Silicon |
| `macos-x64` | `darwin` / `x64` | `25.7.0` | macOS 26 Tahoe Intel（macOS 27 不支持 Intel） |
| `windows-x64` | `win32` / `x64` | `10.0.26300` | Windows 11 26H2 x64 |

- **新账号**：网页登录、手机号验证码登录或手动凭据表单的「客户端画像（协议）」下拉选择；不选默认 `macos-arm64`。手机号登录也会把所选画像写入新账号档案。
- **旧账号迁移**：已有设备档案保留原 `platform` / `arch` / `osRelease` / `hostname` / IP / MAC 等字段，只按现有平台自动补写 `clientProfile`（`darwin-arm64` → `macos-arm64`、`darwin-x64` → `macos-x64`、其他 → `windows-x64`），不会自动换 OS。
- **已有账号切换**：调用 `admin.action` 的 `profile.switch`（兼容 `clientProfile.switch` / `account.profile.switch`），`payload` 传 `{"clientProfile":"windows-x64"}` 或画像字符串；`profile.list` 返回默认值与三套画像。切换会保留同一 `installationId`、三把设备密钥与 `observationInstallationId`，清空旧推理票，再用同一设备重新注册并换票；任一步失败不写入新快照，原画像与旧票保持不变。切换后同一对话会换发新的 `ses_`。
- **伪造网络信息**：每套画像在首次建档时生成并持久化 `hostname` / `username` / 同网段 IPv4 / `255.255.255.0` / 本地管理单播 MAC / 默认网关；macOS 使用 `en0`、`lo0`、`MacBook-Pro-XXXXXX.local`、`user`，`routes` 按 `route -n get default` 过滤为 `gateway: x.x.x.1`；Windows 使用 `Ethernet` 与 `route print` 路由行，切换画像后重新生成一套对应平台的伪造值。

| 请求 | 使用身份 |
|---|---|
| `POST /oauth/token` 换票、资料、模型目录、额度/钱包读 | PhanthyWork sidecar：`user-agent: Bun/1.3.14`、`accept: application/json` |
| 注册前查 `accountScope` 的 profile | 同上 sidecar `Bun/1.3.14` |
| `desktop-installations/register`、`activities/summary`、签到 GET/POST | sidecar `Bun/1.3.14`，版本 `2.56.2`，并带 `v1` 六段签名 |
| 对话 `POST /v1/messages` | 新版 `phanthy-codeo 0.2.22` 内核画像：`phanthy-codeo/0.2.22` + `x-phanthy-client-source: cli` / `x-phanthy-product: phanthy_code` / `x-phanthy-client: cli` / `x-phanthy-project: global` / `x-phanthy-session: ses_*` / `x-phanthy-request: <UUID>` / `x-phanthy-cli-device` + 经 sidecar 补齐的 `x-claude-code-session-id` / `desktop-inference-v2` 证明 |
| 伴随上报 | sidecar `Bun/1.3.14`：`usage/requests`、`task_quality`、`response_feedback` |

对话请求体按 `phanthy-codeo 0.2.22` 直连抓包：`max_tokens = min(模型目录输出上限, 128000)`（目录无上限时 128000）、`thinking: {"type":"adaptive"}`、`output_config: {"effort":"high"}`（宿主传入合法 `reasoning_effort` 时按 low/medium/high/xhigh/max 映射）；system / messages 转为 AI SDK Anthropic block 数组，并按内核规则给前两条 system 与最后两条非 system 消息加 `cache_control: {"type":"ephemeral"}`；有工具时默认 `tool_choice: {"type":"auto"}`；不再发送旧内核的 `context_management`、`metadata.user_id`。

`desktop-inference-v2` 的 canonical 仍为十二段，path 固定 `/v1/messages`，其中 `x-claude-code-session-id` 等于 `x-phanthy-session` 的 `ses_...`；proof 用注册设备的 `inferenceSk` 签名。

会话 ID 复用：同一对话多轮请求固定同一个 `ses_` + 26 base62 的 codeo 会话 ID（同时写入 `x-phanthy-session`、`x-claude-code-session-id`，并作为 `task_quality` 的 sessionId），新对话重新生成；每次请求生成独立 `x-phanthy-request` UUID。会话键优先取宿主传入的 `session`，没有时用首条 system/developer + 首条 user 消息哈希兜底；保存在宿主 conversation 状态（schema=3，24h TTL），并绑定当前 `installationId` + `accountScope` + `clientProfile`——同一对话切换账号、设备或画像时自动生成新会话 ID，旧版状态首次读取自动迁移为新 ID。

伴随上报（对话前先做准入门槛，对话后 best-effort 上报）：

0. **对话前预检**：`POST /api/phanthy_code/task_quality` 发送 `events: []` 空批次心跳（与桌面端 30 秒空批次同形），必须 HTTP 2xx 且响应含 `schemaVersion: 1` 和 `acknowledged` 数组；否则返回 `task_quality_preflight_failed` 并中止，**不会发出 `/v1/messages`**（401 时刷新凭据重试一次预检）；
1. 对话流结束后，从 `/v1/messages` 响应头读取 `request-id`（缺失时回退 `x-request-id`），`POST /api/oauth/usage/requests` 上报 `{"requestIds":[...]}`；
2. `POST /api/phanthy_code/task_quality` 上报 `schemaVersion:1`、`ruleset:desktop-session-v1`、`product:phanthy_work`、`clientVersion:2.56.2`、`clientPlatform:<platform>-<arch>`（`win32-x64` / `darwin-arm64` / `darwin-x64`）、`installationId`、`ownerKey`、`collectionGaps:0`，事件包含 `submitted`、`request_observed`（真实 `requestId` 与响应模型）、`execution_completed`；
3. `GET /api/phanthy_code/response_feedback?sessionId=...&installationId=...` 拉取反馈。

## 登录方式

1. **网页登录**：打开官方授权页，把完整回跳网址粘回来（不能只贴 `code#state`），可按需选择客户端画像。
2. **手机号验证码登录（内置窗口）**：选择客户端画像后点登录，在桌面应用内置窗口中打开 Phanthy 官方登录页 `https://code.phanthy.com/login`（不跳系统浏览器）；在窗口内输入手机号，点击「发送验证码」时官网直接弹出腾讯滑块，完成滑动并输入短信验证码登录；宿主抓到 `phanthy_session` Cookie 后自动走 OAuth 授权码 + PKCE 换票并添加账号。Agent2API 宿主 `login.sms.v1` 只内置 Geetest / Alicom4 / Aliyun 滑块，而 Phanthy 官网强制腾讯 TCaptcha，插件无法在 SMS 表单中直接渲染腾讯滑块，因此采用宿主官方插件同款的内置窗口抓登录方案；插件不会绕过任何验证码，也不会自行发短信。
3. **手动填写凭据**：粘贴 `refresh_token` 或整个 `credentials.json`，可按需选择客户端画像。

登录入口只保留这三种，不再提供「导入凭据文件」方式。

## 登录：为什么必须粘整条网址

Agent2API 宿主在把回调交给插件**之前**就会校验（`plugin_host/wasm/host.rs`）：

```rust
let url = Url::parse(raw).or_else(|_| Url::parse(&format!("http://127.0.0.1{}", raw)))?;
let states: Vec<_> = url.query_pairs().filter(|(k, _)| k == "state").collect();
if !(states.len() == 1 && states[0] == flow) { return Err("登录回调不属于当前流程"); }
```

`query_pairs()` 只读 `?query`，读不到 `#fragment`。所以页面上的 `code#state` 一定会被判“不属于当前流程”；正确做法是复制浏览器地址栏里

```
https://code.phanthy.com/oauth/code/success?code=...&state=login_...
```

整条粘贴。插件把宿主下发的 `flow` 直接当作 OAuth `state`，Phanthy 原样回显，宿主校验才能通过。

## 构建

```powershell
cargo build --target wasm32-unknown-unknown --release
pwsh -File build.ps1 -Package
# dist/agent2api-wasm-phanthy-0.1.13.zip
# dist/agent2api-wasm-phanthy-0.1.13-wasm32-unknown-unknown.zip（社区收录命名）
# dist/...zip.sha256
```

`Cargo.toml` 固定 SDK 提交 `06f39dd8b81ffddc7bb4892c68c6e7eda00cdd4e`，避免 `main` 漂移。本地联调可临时改成 `path = ".../Agent2Providers/wasm/sdk"`。

## 测试

```powershell
node tests/host.mjs target/wasm32-unknown-unknown/release/agent2api_wasm_phanthy.wasm
node tests/webview.mjs target/wasm32-unknown-unknown/release/agent2api_wasm_phanthy.wasm
node tests/e2e.mjs  target/wasm32-unknown-unknown/release/agent2api_wasm_phanthy.wasm
```

如果本机 `8899` 被其他进程占用，可用 `A2A_E2E_PORT=18901` 指定 E2E 的 mock 端口。

`tests/mock-server.mjs` 会真的验签：

- `v1` 六段：方法、路径、时间戳、nonce、body 的 sha256、幂等键；
- `desktop-device-v1` 七段：accountScope、installationId、identity 公钥、推理公钥、时间戳、nonce；
- 新版内核对话画像与 `desktop-inference-v2` 十二段证明：校验 `/v1/messages` 无 query、UA `phanthy-codeo/0.2.22`、`x-phanthy-*` 新版内核头与 `x-phanthy-cli-device` JSON（按 `win32-x64` / `darwin-arm64` / `darwin-x64` 校验主机名、网络接口与路由格式）、`ses_` 会话、独立 `x-phanthy-request` UUID、无旧 Claude Code 头、请求体 `max_tokens`/thinking/cache_control 形态；
- 三画像默认值、登录画像选择、旧账号按平台迁移且保留原字段、已有账号同 `installationId` 重新注册切换、换票、`ses_` 换发、注册失败回滚与全程 mock 校验；
- `tests/webview.mjs` 独立覆盖三种登录方式顺序、手机号登录画像默认值与选择、内置窗口启动、`external` 模式拒绝、未知画像拒绝、来源校验、缺少会话 Cookie、抓取 Cookie 后 OAuth/PKCE 自动换票入账、回调不可重放与取消清理；
- 伴随上报一致性：`usage/requests` 的 requestId、`task_quality` 的 requestId/模型/会话/id 字段及 `response_feedback` 查询参数，必须与 mock 记录的真实对话一一对应。

canonical 拼错、body 二次序列化、请求画像串味或伴随事件对不上都会让 mock 直接失败。

## 协议要点

- 对话统一走 `POST /v1/messages` + `phanthy-codeo 0.2.22` 请求画像 + `x-phanthy-desktop-session` / `x-phanthy-proof-*`；证明用 `inferenceSk` 签 `desktop-inference-v2` 十二段 canonical（path `/v1/messages`，session 字段取 `x-claude-code-session-id` = `x-phanthy-session`）；
- 所有宿主的 `system` 在转发前统一替换为官方 `phanthy-codeo` 模板（单 block，动态填充模型名/模型 ID、工作目录、git 状态、Platform、日期）；支持从 `Working directory` / `Primary working directory` / `cwd` / `<cwd>`、`Platform` / `OS` / `<platform>`、`Today's date ...` 等环境上下文读取，缺失时回落默认值；宿主原有 system 与 ZCode 身份不再进入上游；
- 消息层继续清洗宿主 / 第三方 Agent 注入提示词中的模型、厂商与当前模型身份提醒（`system` / `developer` 消息，以及 `<system-reminder>`、`<environment_context>`、`<user_instructions>`、`<environment_details>`、`Instructions from:` 等以 `user` 角色注入的上下文块）；保留注入块边界、项目规则与块外真实用户输入；清洗位于 `task_quality` 预检与 `/v1/messages` 之前，大文本单遍扫描避免插件资源上限；
- 数据面、注册/签到、伴随接口统一使用 sidecar `Bun/1.3.14`；设备注册版本 `2.56.2`，请求头只保留桌面端画像；
- `installationId = "di_" + b64url(sha256(SPKI_DER[12:]))`，只由 identity 公钥派生；切换画像保留同一 installationId 与三把设备密钥；
- 设备注册 canonical 与 `x-desktop-timestamp` / `x-desktop-nonce` 同源；注册幂等键带 `platform-arch`，同设备切换平台可触发重新注册；
- 409 `desktop_installation_conflict` 保留原状态码，不包装成 403。

## 已知限制与风险

- 三套画像均为可选，默认 `macos-arm64`；已有账号不会自动换 OS，旧字段保留，只有显式切换才重注册设备画像；
- 服务端是否允许同一 `installationId` 改 `platform` 重新 register 需实测账号确认；若返回 409/错误，插件会回滚并保留原设备快照，账号画像不变；
- 插件没有常驻进程：对话前发送一次 `task_quality` 空 batch 作为准入门槛，不做桌面端 30 秒轮询；`rewards` 仅在查询额度时读取，不做 5 秒轮询；启动埋点 `product_events` 未模拟；
- 409 是账号级终态，需在官方桌面端解绑，插件不绕过；
- 上游没有按模型的额度，限制器条件只能落到账号级；
- 非官方客户端：把个人订阅额度转成对外 API 可能违反服务条款，存在风控与封禁风险，请勿用于重要账号；
- 0.1.11 仅统一 `system` 层；`tools` 仍保留各宿主原生工具名/schema，ZCode 消息层的 `.zcode` 路径与宿主注入模板清理留待后续版本；

## Agent2API 社区收录

仓库根目录含 `pack.json`（`protocol: 1`）与 `wasm.json`（`abi: 1`，origins 仅 `https://code.phanthy.com`），Release 资产按 `{id}-{version}-wasm32-unknown-unknown.zip` 命名，仓库 Topic 为 `agent2api-plugin`，符合官方「GitHub 打标签自动收录」规则。

## 许可

MIT。协议事实来自公开文档与逆向结果，代码为本仓库独立实现。