// 本地 mock 上游：按 PhanthyWork 桌面端 2.56.2 + 新版 phanthy-codeo 0.2.22 内核画像校验对话与伴随上报。
// 覆盖 /v1/messages（无 beta=true）头/体/证明、request-id、usage/requests、task_quality、response_feedback。
import http from "node:http";
import crypto from "node:crypto";

const port = Number(process.argv[2] || 8899);
const ACCOUNT_ID = process.argv[3] || "acct-1";
const TRIAL = process.argv[4] === "trial";
const RESERVED = process.argv[4] === "reserved";
const CODEO_UA = "phanthy-codeo/0.2.22";
const APP_VERSION = "2.56.2";
const LEGACY_CLAUDE_HEADERS = [
  "anthropic-beta",
  "anthropic-dangerous-direct-browser-access",
  "x-app",
  "x-stainless-arch",
  "x-stainless-lang",
  "x-stainless-os",
  "x-stainless-package-version",
  "x-stainless-retry-count",
  "x-stainless-runtime",
  "x-stainless-runtime-version",
  "x-stainless-timeout",
  "x-request-id",
];
const state = {
  identityPk: null,
  devicePk: null,
  inferencePk: null,
  installationId: null,
  observationInstallationId: null,
  claimed: false,
  bills: [],
  v1Checked: 0,
  proofChecked: 0,
  desktopChatChecked: 0,
  usageRequestsChecked: 0,
  taskQualityChecked: 0,
  taskQualityPreflights: 0,
  taskQualityRejected: 0,
  failTaskQuality: false,
  failRegister: false,
  refreshMode: "ok",
  registrations: [],
  currentPlatform: null,
  feedbackChecked: 0,
  usageReported: [],
  taskQualityBatches: [],
  feedbackPulls: [],
  failures: [],
  requests: [],
  chatCalls: [],
  legacyHeadersSeen: [],
};

const b64u = (buf) => Buffer.from(buf).toString("base64url");
const sha = (text) => b64u(crypto.createHash("sha256").update(text).digest());
const json = (res, status, body, headers = {}) => {
  const text = JSON.stringify(body);
  res.writeHead(status, {
    "content-type": "application/json",
    "content-length": Buffer.byteLength(text),
    ...headers,
  });
  res.end(text);
};

function verify(pk, message, signature) {
  try {
    const key = crypto.createPublicKey({ key: Buffer.from(pk, "base64url"), format: "der", type: "spki" });
    return crypto.verify(null, Buffer.from(message), key, Buffer.from(signature, "base64url"));
  } catch {
    return false;
  }
}

function readBody(req) {
  return new Promise((resolve) => {
    const chunks = [];
    req.on("data", (chunk) => chunks.push(chunk));
    req.on("end", () => resolve(Buffer.concat(chunks)));
  });
}

function checkV1(req, raw, path) {
  const signature = req.headers["x-desktop-signature"];
  if (!signature) return "缺少 x-desktop-signature";
  const canonical = [
    "v1",
    req.method,
    path,
    req.headers["x-desktop-timestamp"],
    req.headers["x-desktop-nonce"],
    sha(raw.toString("utf8")),
    req.headers["idempotency-key"] || "",
  ].join("\n");
  if (!verify(state.identityPk, canonical, signature)) return "v1 签名不匹配";
  state.v1Checked += 1;
  return null;
}

function accessJwt() {
  const header = b64u(JSON.stringify({ alg: "RS256", typ: "JWT" }));
  const payload = b64u(JSON.stringify({
    sub: ACCOUNT_ID,
    iat: Math.floor(Date.now() / 1000),
    exp: Math.floor(Date.now() / 1000) + 1800,
  }));
  return `${header}.${payload}.${b64u(crypto.randomBytes(16))}`;
}

function jwt() {
  const header = b64u(JSON.stringify({ alg: "EdDSA", typ: "JWT" }));
  const payload = b64u(JSON.stringify({
    exp: Math.floor(Date.now() / 1000) + 3600,
    sub: ACCOUNT_ID,
    proof_version: 2,
    inference_public_key: state.inferencePk,
    installation_id: state.installationId,
  }));
  return `${header}.${payload}.${b64u(crypto.randomBytes(64))}`;
}

function checkProof(req, raw, path) {
  const token = req.headers["x-phanthy-desktop-session"];
  const signature = req.headers["x-phanthy-proof-signature"];
  if (!token || !signature) return "缺少 desktop-inference-v2 证明";
  const canonical = [
    "desktop-inference-v2",
    req.method,
    path,
    req.headers["x-phanthy-proof-timestamp"],
    req.headers["x-phanthy-proof-nonce"],
    sha(raw.toString("utf8")),
    sha(req.headers.authorization || ""),
    sha(token),
    req.headers["x-request-id"] || "",
    req.headers["x-claude-code-session-id"] || "",
    req.headers["x-phanthy-expert-id"] || "",
    req.headers["x-phanthy-skill-names"] || "",
  ].join("\n");
  if (!verify(state.inferencePk, canonical, signature)) return "desktop-inference-v2 签名不匹配";
  state.proofChecked += 1;
  return null;
}

function isIsoMs(text) {
  return typeof text === "string" && /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/.test(text);
}

function cliDeviceLooksValid(cliDevice) {
  if (!cliDevice) return false;
  const isMac = cliDevice.platform === "darwin";
  const isWin = cliDevice.platform === "win32";
  if (!isMac && !isWin) return false;
  if (!["arm64", "x64"].includes(cliDevice.arch)) return false;
  if (isMac && !/^\d+\.\d+\.\d+$/.test(cliDevice.osRelease || "")) return false;
  if (isWin && (cliDevice.arch !== "x64" || !/^10\.0\.\d{5}$/.test(cliDevice.osRelease || ""))) return false;
  const hostnameOk = isMac
    ? /^MacBook-Pro-[0-9A-Za-z-]+\.local$/.test(cliDevice.hostname || "")
    : /^DESKTOP-[0-9A-Za-z]+$/.test(cliDevice.hostname || "");
  const usernameOk = isMac ? cliDevice.username === "user" : /^user[0-9a-zA-Z]+$/.test(cliDevice.username || "");
  const external = (cliDevice.networkInterfaces || []).find((item) => item.internal === false);
  const loopback = (cliDevice.networkInterfaces || []).find((item) => item.internal === true);
  const routesOk = Array.isArray(cliDevice.routes) && cliDevice.routes.length > 0
    && (isMac
      ? cliDevice.routes.every((line) => typeof line === "string" && !line.includes("On-link")) && cliDevice.routes.some((line) => line.startsWith("gateway: "))
      : cliDevice.routes.some((line) => String(line).includes("0.0.0.0")) && cliDevice.routes.some((line) => String(line).includes("On-link")));
  return cliDevice.version === 1
    && cliDevice.cliVersion === "0.2.22"
    && /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/.test(cliDevice.collectedAt || "")
    && hostnameOk
    && usernameOk
    && isIsoMs(cliDevice.collectedAt)
    && Array.isArray(cliDevice.ipCandidates)
    && cliDevice.ipCandidates.length > 0
    && cliDevice.ipCandidates.every((ip) => /^\d{1,3}(\.\d{1,3}){3}$/.test(ip))
    && Array.isArray(cliDevice.networkInterfaces)
    && cliDevice.networkInterfaces.length >= 2
    && Boolean(external)
    && external.name === (isMac ? "en0" : "Ethernet")
    && external.family === "IPv4"
    && typeof external.address === "string"
    && typeof external.cidr === "string"
    && external.netmask === "255.255.255.0"
    && /^([0-9a-f]{2}:){5}[0-9a-f]{2}$/.test(external.mac || "")
    && Boolean(loopback)
    && loopback.name === (isMac ? "lo0" : "Loopback Pseudo-Interface 1")
    && loopback.address === "127.0.0.1"
    && routesOk
    && typeof cliDevice.defaultGateway === "string"
    && /^\d{1,3}(\.\d{1,3}){3}$/.test(cliDevice.defaultGateway);
}

const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, `http://127.0.0.1:${port}`);
  const path = url.pathname;
  const raw = await readBody(req);
  const contentType = String(req.headers["content-type"] || "");
  let body = {};
  if (raw.length) {
    if (contentType.includes("json")) body = JSON.parse(raw.toString("utf8"));
    else body = Object.fromEntries(new URLSearchParams(raw.toString("utf8")));
  }
  const ua = String(req.headers["user-agent"] || "");
  const seenLegacy = LEGACY_CLAUDE_HEADERS.filter((name) => req.headers[name] !== undefined);
  if (seenLegacy.length) {
    state.legacyHeadersSeen.push({ path, headers: seenLegacy });
    state.failures.push(`${path}: 出现旧 Claude Code 请求头 ${seenLegacy.join(",")}`);
  }
  if (ua.startsWith("phanthy-code-launcher/") || ua.startsWith("phanthy-code-cli/")) {
    state.failures.push(`${path}: 出现旧身份 UA ${ua}`);
  }
  state.requests.push({
    method: req.method,
    path,
    query: url.search,
    ua,
    accept: String(req.headers.accept || ""),
    signed: Boolean(req.headers["x-desktop-signature"] || req.headers["x-phanthy-proof-signature"]),
  });

  try {
    if (path === "/__control") {
      if (typeof body.failTaskQuality === "boolean") state.failTaskQuality = body.failTaskQuality;
      if (typeof body.failRegister === "boolean") state.failRegister = body.failRegister;
      if (typeof body.refreshMode === "string") state.refreshMode = body.refreshMode;
      return json(res, 200, { failTaskQuality: state.failTaskQuality, failRegister: state.failRegister, refreshMode: state.refreshMode });
    }
    if (path === "/oauth/token") {
      if (state.refreshMode === "invalid_grant") {
        return json(res, 400, { error: { code: "invalid_grant", message: "Refresh token is invalid or expired." } });
      }
      if (state.refreshMode === "error500") {
        return json(res, 500, { error: { message: "simulated upstream failure" } });
      }
      return json(res, 200, { access_token: accessJwt(), refresh_token: "rt_next_456", expires_in: 1800, token_type: "Bearer" });
    }
    if (path === "/api/oauth/profile") {
      return json(res, 200, { account: { uuid: ACCOUNT_ID, email: "demo@example.com", name: "Demo" } });
    }
    if (path === "/api/oauth/desktop-installations/register") {
      if (state.failRegister) {
        return json(res, 500, { error: { message: "simulated register failure" } });
      }
      state.identityPk = body.public_key;
      state.devicePk = body.device_public_key;
      state.inferencePk = body.inference_public_key;
      const pubDer = Buffer.from(body.public_key, "base64url");
      const installation = "di_" + b64u(crypto.createHash("sha256").update(pubDer.subarray(12)).digest());
      state.installationId = installation;
      if (body.edition !== "phanthy_work" || body.version !== APP_VERSION) {
        state.failures.push(`设备注册版本/版本类型异常: ${body.edition}/${body.version}`);
      }
      if (!["windows", "macos", "linux"].includes(body.platform)) {
        state.failures.push(`设备注册 platform 异常: ${body.platform}`);
      }
      state.currentPlatform = body.platform;
      state.registrations.push({
        platform: body.platform,
        version: body.version,
        installationId: installation,
        idempotency: req.headers["idempotency-key"] || "",
      });
      const canonical = [
        "desktop-device-v1",
        ACCOUNT_ID,
        installation,
        body.public_key,
        body.inference_public_key,
        req.headers["x-desktop-timestamp"],
        req.headers["x-desktop-nonce"],
      ].join("\n");
      const ok = verify(state.devicePk, canonical, body.device_signature);
      if (!ok) state.failures.push("设备注册签名不匹配");
      return json(res, 200, { registered: ok });
    }
    if (path === "/api/oauth/activities/summary") {
      const problem = checkV1(req, raw, path);
      if (problem) state.failures.push(`summary: ${problem}`);
      return json(res, 200, {
        desktop_inference_token: jwt(),
        feature_flags: { daily_enabled: true },
        daily: { status: state.claimed ? "granted_today" : "eligible_today", server_date: "2026-12-14", streak: 3 },
      });
    }
    if (path === "/api/oauth/activities/daily-login/claim") {
      const problem = checkV1(req, raw, path);
      if (problem) state.failures.push(`claim: ${problem}`);
      if (!/^daily:di_[A-Za-z0-9_-]+:2026-12-14$/.test(req.headers["idempotency-key"] || "")) {
        state.failures.push(`claim 幂等键异常: ${req.headers["idempotency-key"]}`);
      }
      if (!state.claimed) {
        state.claimed = true;
        state.bills.push({ id: "bill-1", event_name: "daily_login", points: 12, created_at: "2026-12-14T08:00:00.000Z" });
        return json(res, 200, { claimed: true });
      }
      return json(res, 409, { error: { message: "already claimed" } });
    }
    if (path === "/api/oauth/rewards") {
      const problem = checkV1(req, raw, path);
      if (problem) state.failures.push(`rewards: ${problem}`);
      return json(res, 200, {
        daily: { server_date: "2026-12-14", status: state.claimed ? "granted_today" : "eligible_today", streak: 3 },
        bills: state.bills,
      });
    }
    if (path === "/api/phanthy_code/models") {
      return json(res, 200, {
        models: [
          { id: "phanthy/claude-sonnet-4.5", name: "Sonnet 4.5", limits: { max_output_tokens: 64000 } },
          { id: "phanthy/deepseek-v4.1-flash-1017", name: "DeepSeek V4.1 Flash" },
          { id: "phanthy/gpt-5.1", name: "GPT 5.1" },
        ],
      });
    }
    if (path === "/api/work/rewards") {
      if (TRIAL) {
        return json(res, 200, {
          wallet: {
            availablePoints: 0,
            totalPoints: 0,
            reservedPoints: 0,
            expiringWithin30Days: 3000,
            nextExpiry: "2027-01-13T16:41:41.974Z",
            sourceSummaries: {
              subscription: {
                remainingPoints: 3000,
                usedPoints: 0,
                totalPoints: 3000,
                expiresAt: "2027-01-13T16:41:41.974Z",
              },
            },
          },
        });
      }
      if (RESERVED) {
        return json(res, 200, {
          wallet: {
            availablePoints: 4354,
            reservedPoints: 9,
            balancePoints: 4363,
            accountBalancePoints: 4363,
            totalPoints: 4500,
            status: "active",
            expiringWithin30Days: 4354,
            nextExpiry: "2027-01-13T16:41:41.974Z",
            availableBySource: {
              subscription: 2854,
              campaign: 1500,
              referral: 0,
              compensation: 0,
              refund: 0,
              adjustment: 0,
              carryover: 0,
              migration: 0,
              purchase: 0,
            },
            remainingBySource: {
              subscription: 2863,
              campaign: 1500,
              referral: 0,
              compensation: 0,
              refund: 0,
              adjustment: 0,
              carryover: 0,
              migration: 0,
              purchase: 0,
            },
            sourceSummaries: {
              subscription: {
                remainingPoints: 2863,
                usedPoints: 137,
                totalPoints: 3000,
                expiresAt: "2027-01-13T16:41:41.974Z",
              },
              campaign: {
                remainingPoints: 1500,
                usedPoints: 0,
                totalPoints: 1500,
                expiresAt: "2027-01-13T16:42:34.877Z",
                latestExpiresAt: "2027-01-17T16:20:01.271Z",
              },
            },
            campaignPools: [
              { name: "每日登录", remainingPoints: 300, usedPoints: 0, totalPoints: 300, expiresAt: "2027-01-13T16:42:34.877Z" },
              { name: "每日登录", remainingPoints: 300, usedPoints: 0, totalPoints: 300, expiresAt: "2027-01-15T07:46:56.677Z" },
              { name: "每日登录", remainingPoints: 300, usedPoints: 0, totalPoints: 300, expiresAt: "2027-01-15T16:06:28.857Z" },
              { name: "每日登录", remainingPoints: 300, usedPoints: 0, totalPoints: 300, expiresAt: "2027-01-16T16:01:34.215Z" },
              { name: "每日登录", remainingPoints: 300, usedPoints: 0, totalPoints: 300, expiresAt: "2027-01-17T16:20:01.271Z" },
            ],
          },
        });
      }
      return json(res, 200, {
        wallet: {
          availablePoints: 3281,
          totalPoints: 3300,
          reservedPoints: 0,
          expiringWithin30Days: 3281,
          nextExpiry: "2027-01-13T16:41:41.974Z",
          sourceSummaries: {
            subscription: {
              remainingPoints: 2981,
              usedPoints: 19,
              totalPoints: 3000,
              expiresAt: "2027-01-13T16:41:41.974Z",
            },
            campaign: {
              remainingPoints: 300,
              usedPoints: 0,
              totalPoints: 300,
              expiresAt: "2027-01-13T16:42:34.877Z",
            },
          },
        },
      });
    }
    if (path === "/api/oauth/usage/summary") {
      return json(res, 200, { plan: { name: TRIAL ? "体验版" : "Pro", expires_at: "2027-01-13T16:41:41.974Z" } });
    }
    if (path === "/api/oauth/usage/requests") {
      if (req.method !== "POST" || ua !== "Bun/1.3.14" || req.headers.accept !== "*/*") {
        state.failures.push(`usage/requests 请求画像异常: ${req.method} ${ua} ${req.headers.accept}`);
      }
      const ids = Array.isArray(body.requestIds) ? body.requestIds : [];
      if (!ids.length) state.failures.push("usage/requests requestIds 为空");
      for (const id of ids) {
        const known = state.chatCalls.find((call) => call.requestId === id);
        if (!known) state.failures.push(`usage/requests 报告了未知 requestId: ${id}`);
        state.usageReported.push(id);
      }
      state.usageRequestsChecked += 1;
      return json(res, 200, {
        requests: ids.map((id) => ({ request_id: id, status: "settled", cost_points: 0 })),
      });
    }
    if (path === "/api/phanthy_code/response_feedback") {
      if (req.method !== "GET" || ua !== "Bun/1.3.14") {
        state.failures.push(`response_feedback 请求画像异常: ${req.method} ${ua}`);
      }
      const sessionId = url.searchParams.get("sessionId") || "";
      const installationId = url.searchParams.get("installationId") || "";
      if (!state.chatCalls.some((call) => call.claude === sessionId)) {
        state.failures.push(`response_feedback sessionId 未在对话中出现: ${sessionId}`);
      }
      if (!state.observationInstallationId || installationId !== state.observationInstallationId) {
        state.failures.push(`response_feedback installationId 不匹配: ${installationId}`);
      }
      state.feedbackChecked += 1;
      state.feedbackPulls.push({ sessionId, installationId });
      return json(res, 200, { schemaVersion: 1, feedbacks: [] });
    }
    if (path === "/api/phanthy_code/task_quality") {
      if (req.method !== "POST" || ua !== "Bun/1.3.14" || req.headers.accept !== "*/*") {
        state.failures.push(`task_quality 请求画像异常: ${req.method} ${ua} ${req.headers.accept}`);
      }
      if (state.failTaskQuality) {
        state.taskQualityRejected += 1;
        return json(res, 503, { error: { message: "task_quality temporarily unavailable" } });
      }
      const metaProblems = [];
      if (body.schemaVersion !== 1) metaProblems.push("schemaVersion");
      if (body.ruleset !== "desktop-session-v1") metaProblems.push("ruleset");
      const expectedOwnerKey = crypto.createHash("sha256").update(JSON.stringify(["task-quality", ACCOUNT_ID])).digest("hex");
      if (body.ownerKey !== expectedOwnerKey) metaProblems.push("ownerKey 与 access_token.sub 不匹配");
      if (body.product !== "phanthy_work") metaProblems.push("product");
      if (body.clientVersion !== APP_VERSION) metaProblems.push("clientVersion");
      const allowedPlatforms = state.currentPlatform === "windows"
        ? ["win32-x64"]
        : state.currentPlatform === "macos"
          ? ["darwin-arm64", "darwin-x64"]
          : ["win32-x64", "darwin-arm64", "darwin-x64", "linux-x64"];
      if (!allowedPlatforms.includes(body.clientPlatform)) metaProblems.push("clientPlatform");
      const uuidV4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
      if (!uuidV4.test(body.installationId || "")) {
        metaProblems.push("installationId 非独立 UUIDv4");
      } else {
        if (body.installationId === state.installationId) metaProblems.push("installationId 与签名 di_ 安装 ID 相同");
        if (state.observationInstallationId && body.installationId !== state.observationInstallationId) metaProblems.push("task_quality observationInstallationId 不一致");
        if (!state.observationInstallationId) state.observationInstallationId = body.installationId;
      }
      if (body.collectionGaps !== 0) metaProblems.push("collectionGaps");
      const events = Array.isArray(body.events) ? body.events : [];
      if (!events.length) {
        if (metaProblems.length) state.failures.push(`task_quality 预检校验失败: ${metaProblems.join("; ")}`);
        state.taskQualityPreflights += 1;
        state.taskQualityChecked += 1;
        return json(res, 200, { schemaVersion: 1, acknowledged: [], collectionGaps: 0 });
      }
      const eventIds = events.map((event) => String(event.id || ""));
      if (eventIds.some((id, index) => index > 0 && eventIds[index - 1] > id)) {
        metaProblems.push("events 未按 event.id 升序排列");
      }
      const types = events.map((event) => event.type);
      for (const required of ["submitted", "request_observed", "execution_completed"]) {
        if (!types.includes(required)) metaProblems.push(`缺少事件 ${required}`);
      }
      for (const event of events) {
        if (!event.id || !event.sessionId || !event.taskId || !isIsoMs(event.at)) {
          metaProblems.push(`事件字段异常: ${JSON.stringify(event).slice(0, 120)}`);
        }
      }
      const requestEvent = events.find((event) => event.type === "request_observed" && event.requestId);
      if (!requestEvent) {
        metaProblems.push("缺少带 requestId 的 request_observed");
      } else {
        const chat = state.chatCalls.find((call) => call.requestId === requestEvent.requestId);
        if (!chat) metaProblems.push(`task_quality requestId 未对应真实请求: ${requestEvent.requestId}`);
        else if (requestEvent.sessionId !== chat.claude) metaProblems.push("task_quality sessionId 与对话不一致");
      }
      const modelEvent = events.find((event) => event.type === "request_observed" && event.model);
      if (!modelEvent) {
        metaProblems.push("缺少带 model 的 request_observed");
      } else {
        const sessionId = modelEvent.sessionId;
        const chat = state.chatCalls.find((call) => call.claude === sessionId);
        if (!chat || modelEvent.model !== chat.responseModel) {
          metaProblems.push(`task_quality model 不一致: ${modelEvent.model}`);
        }
      }
      if (metaProblems.length) state.failures.push(`task_quality 校验失败: ${metaProblems.join("; ")}`);
      state.taskQualityChecked += 1;
      state.taskQualityBatches.push(body);
      return json(res, 200, { schemaVersion: 1, acknowledged: events.map((event) => event.id), collectionGaps: 0 });
    }
    if (path === "/v1/messages") {
      const codeoSession = String(req.headers["x-phanthy-session"] || "");
      const claudeSession = String(req.headers["x-claude-code-session-id"] || "");
      const phanthyRequest = String(req.headers["x-phanthy-request"] || "");
      let cliDevice = null;
      try {
        cliDevice = JSON.parse(Buffer.from(String(req.headers["x-phanthy-cli-device"] || ""), "base64url").toString("utf8"));
      } catch {
        cliDevice = null;
      }
      const messageBlocks = Array.isArray(body.messages) && body.messages.length > 0 && body.messages.every((message) => Array.isArray(message.content));
      const cachedMessage = Array.isArray(body.messages) && body.messages.some((message) => Array.isArray(message.content) && message.content.some((block) => block?.cache_control?.type === "ephemeral"));
      const cachedSystem = Array.isArray(body.system) && body.system.length > 0 && body.system[body.system.length - 1]?.cache_control?.type === "ephemeral";
      const systemText = Array.isArray(body.system)
        ? body.system.map((block) => (typeof block === "string" ? block : block?.text || "")).join("\n")
        : typeof body.system === "string"
          ? body.system
          : "";
      const messageTexts = Array.isArray(body.messages)
        ? body.messages.map((message) =>
            Array.isArray(message.content)
              ? message.content.map((block) => (typeof block === "string" ? block : block?.text || "")).join("")
              : String(message.content || ""),
          )
        : [];
      const checks = {
        taskQualityPreflight: state.taskQualityPreflights >= state.chatCalls.length + 1,
        noBetaQuery: url.search === "",
        userAgent: ua === CODEO_UA,
        accept: req.headers.accept === "*/*",
        acceptEncoding: String(req.headers["accept-encoding"] || "").includes("gzip"),
        anthropicVersion: req.headers["anthropic-version"] === "2023-06-01",
        clientSource: req.headers["x-phanthy-client-source"] === "cli",
        product: req.headers["x-phanthy-product"] === "phanthy_code",
        client: req.headers["x-phanthy-client"] === "cli",
        project: req.headers["x-phanthy-project"] === "global",
        sessionFormat: /^ses_[0-9A-Za-z]{26}$/.test(codeoSession),
        sessionMirror: claudeSession === codeoSession,
        requestUuid: /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(phanthyRequest),
        cliDevice: cliDeviceLooksValid(cliDevice),
        proofHeaders: Boolean(req.headers["x-phanthy-desktop-session"]) && Boolean(req.headers["x-phanthy-proof-signature"]),
        stream: body.stream === true,
        maxTokensFromCatalog: body.max_tokens === 64000,
        thinking: body.thinking?.type === "adaptive" && !Object.prototype.hasOwnProperty.call(body.thinking || {}, "display"),
        outputConfig: body.output_config?.effort === "high",
        noMetadata: !Object.prototype.hasOwnProperty.call(body, "metadata"),
        noContextManagement: !Object.prototype.hasOwnProperty.call(body, "context_management"),
        messagesBlocks: messageBlocks,
        cachedMessages: cachedMessage,
        cachedSystem,
        model: typeof body.model === "string" && body.model.length > 0,
      };
      const failedChecks = Object.entries(checks).filter(([, ok]) => !ok).map(([name]) => name);
      const proofProblem = checkProof(req, raw, "/v1/messages");
      if (failedChecks.length || proofProblem) {
        state.failures.push(`对话画像校验失败: ${failedChecks.join(",")} proof=${proofProblem || "ok"}`);
        return json(res, 403, { error: { code: "request_not_authorized", message: "not desktop client" } });
      }
      state.desktopChatChecked += 1;
      const requestId = `req_${String(state.chatCalls.length + 1).padStart(3, "0")}`;
      const tail = String(body.model).split("/").pop();
      const responseModel = `phanthy.com/${tail}`;
      state.chatCalls.push({
        requestId,
        claude: codeoSession,
        codeoSession,
        phanthyRequest,
        model: String(body.model),
        responseModel,
        query: url.search,
        maxTokens: body.max_tokens,
        thinking: body.thinking,
        outputConfig: body.output_config,
        systemBlocks: Array.isArray(body.system) ? body.system.length : 0,
        messageBlocks,
        cachedMessage,
        cachedSystem,
        cliDevice,
        systemText,
        messageTexts,
      });
      res.writeHead(200, {
        "content-type": "text/event-stream",
        "request-id": requestId,
        "x-request-id": requestId,
      });
      const send = (type, payload) => res.write(`event: ${type}\ndata: ${JSON.stringify({ type, ...payload })}\n\n`);
      // 贴近线上形态：message_start 的 input_tokens 是未命中缓存的部分占位，
      // message_delta 才带真实的未命中（21）+ 缓存命中（100）两个读数。
      send("message_start", { message: { model: responseModel, usage: { input_tokens: 100, cache_read_input_tokens: 0, output_tokens: 0 } } });
      send("content_block_delta", { index: 0, delta: { type: "text_delta", text: "你好" } });
      send("content_block_delta", { index: 0, delta: { type: "text_delta", text: "，世界" } });
      send("message_delta", { delta: { stop_reason: "end_turn" }, usage: { input_tokens: 21, cache_read_input_tokens: 100, output_tokens: 5 } });
      send("message_stop", {});
      return res.end();
    }
    if (path === "/__state") {
      return json(res, 200, {
        installationId: state.installationId,
        observationInstallationId: state.observationInstallationId,
        failures: state.failures,
        v1Checked: state.v1Checked,
        proofChecked: state.proofChecked,
        desktopChatChecked: state.desktopChatChecked,
        usageRequestsChecked: state.usageRequestsChecked,
        taskQualityChecked: state.taskQualityChecked,
        taskQualityPreflights: state.taskQualityPreflights,
        taskQualityRejected: state.taskQualityRejected,
        failTaskQuality: state.failTaskQuality,
        failRegister: state.failRegister,
        registrations: state.registrations,
        currentPlatform: state.currentPlatform,
        feedbackChecked: state.feedbackChecked,
        legacyHeadersSeen: state.legacyHeadersSeen,
        usageReported: state.usageReported,
        taskQualityBatches: state.taskQualityBatches,
        feedbackPulls: state.feedbackPulls,
        requests: state.requests,
        chatCalls: state.chatCalls,
      });
    }
    return json(res, 404, { error: { message: `no route ${path}` } });
  } catch (error) {
    state.failures.push(String(error));
    return json(res, 500, { error: { message: String(error) } });
  }
});

server.listen(port, "127.0.0.1", () => console.log(`mock upstream on ${port}`));