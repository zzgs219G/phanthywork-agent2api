// 端到端：真实 wasm + 本地 mock 上游（校验签名），覆盖模型、签到、额度、流式对话。
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import crypto from "node:crypto";
import net from "node:net";
import { spawn, execFileSync } from "node:child_process";

const WASM = process.argv[2] || "target/wasm32-unknown-unknown/release/agent2api_wasm_phanthy.wasm";
const PORT = Number(process.env.A2A_E2E_PORT || 8899);
const BASE = `http://127.0.0.1:${PORT}`;

const mock = spawn(process.execPath, ["tests/mock-server.mjs", String(PORT)], { stdio: ["ignore", "pipe", "inherit"] });
await new Promise((resolve) => mock.stdout.on("data", (chunk) => String(chunk).includes("mock upstream") && resolve()));

function curl({ method, url, headers, body }) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "a2a-http-"));
  const headerFile = path.join(dir, "h.txt");
  const bodyFile = path.join(dir, "b.bin");
  const inputFile = path.join(dir, "in.bin");
  if (body) fs.writeFileSync(inputFile, Buffer.from(body, "base64"));
  const args = ["-sS", "-D", headerFile, "-o", bodyFile, "-X", method, "--max-time", "25", "-H", "Expect:", url];
  for (const [name, value] of Object.entries(headers || {})) args.push("-H", `${name}: ${value}`);
  if (body) args.push("--data-binary", `@${inputFile}`);
  execFileSync("curl.exe", args, { stdio: ["ignore", "ignore", "pipe"] });
  const rawHeaders = fs.readFileSync(headerFile, "utf8").split(/\r?\n/).filter(Boolean);
  const status = Number((rawHeaders[0].match(/\s(\d{3})\s/) || [])[1] || 0);
  const headersOut = {};
  for (const line of rawHeaders.slice(1)) {
    const index = line.indexOf(":");
    if (index > 0) headersOut[line.slice(0, index).trim().toLowerCase()] = line.slice(index + 1).trim();
  }
  const data = fs.readFileSync(bodyFile);
  fs.rmSync(dir, { recursive: true, force: true });
  return { status, headers: headersOut, data };
}

class Host {
  constructor(account) {
    this.state = { account, stream: [], handles: new Map(), next: 1, kv: {} };
    this.requests = [];
    this.memory = null;
    this.instance = null;
    const imports = {
      agent2api: {
        call: (ptr, len) => {
          const request = JSON.parse(this.read(ptr, len));
          this.requests.push(request);
          const reply = this.dispatch(request);
          const bytes = Buffer.from(JSON.stringify(reply));
          const out = this.instance.exports.a2a_alloc(bytes.length);
          new Uint8Array(this.memory.buffer, out, bytes.length).set(bytes);
          this.reply = { ptr: out, len: bytes.length };
          return bytes.length;
        },
        read: (ptr, cap) => {
          const bytes = new Uint8Array(this.memory.buffer, this.reply.ptr, this.reply.len);
          new Uint8Array(this.memory.buffer, ptr, Math.min(cap, bytes.length)).set(bytes);
          return bytes.length;
        },
      },
    };
    this.instance = new WebAssembly.Instance(new WebAssembly.Module(fs.readFileSync(WASM)), imports);
    this.memory = this.instance.exports.memory;
  }

  read(ptr, len) {
    return Buffer.from(new Uint8Array(this.memory.buffer, ptr, len)).toString("utf8");
  }

  dispatch({ method, params }) {
    switch (method) {
      case "clock.now": return { result: Date.now() };
      case "random.bytes": return { result: crypto.randomBytes(params.length).toString("base64") };
      case "runtime.platform": return { result: "win" };
      case "runtime.architecture": return { result: "x86_64" };
      case "lock.acquire": return { result: "lock" };
      case "lock.release": return { result: true };
      case "state.get": {
        const key = `${params.scope}:${params.conversation || params.session || ""}:${params.key}`;
        const entry = this.state.kv[key];
        return {
          result: {
            revision: entry?.revision ?? 0,
            schema: params.schema,
            value: entry?.value ?? null,
            compatible: !entry || entry.schema === params.schema,
          },
        };
      }
      case "state.compare_exchange": {
        const key = `${params.scope}:${params.conversation || params.session || ""}:${params.key}`;
        const current = this.state.kv[key] ?? { revision: 0, value: null };
        if (current.revision !== params.revision) return { result: { updated: false } };
        this.state.kv[key] = { revision: current.revision + 1, schema: params.schema, value: params.value };
        return { result: { updated: true } };
      }
      case "account.get": return this.state.account ? { result: this.state.account } : { error: { message: "no account" } };
      case "account.update":
        this.state.account = { secret: params.secret, public: params.public };
        return { result: { updated: true } };
      case "catalog.get": return { result: this.state.catalog || { models: [], meta: { remote: false } } };
      case "stream.head":
        this.state.stream.push({ kind: "head", status: params.status });
        return { result: true };
      case "stream.event":
        this.state.stream.push({ kind: "event", data: params });
        return { result: true };
      case "stream.chunk":
        this.state.sse = (this.state.sse || "") + Buffer.from(params.data, "base64").toString("utf8");
        return { result: true };
      case "protocol.request": {
        const source = params.body || {};
        const messages = Array.isArray(source.messages) ? source.messages : [];
        const system = messages.filter((m) => m.role === "system").map((m) => m.content).join("\n");
        const converted = {
          model: params.model,
          max_tokens: source.max_tokens || 8192,
          messages: messages.filter((m) => m.role !== "system").map((m) => ({ role: m.role, content: m.content })),
          stream: true,
        };
        if (system) converted.system = system;
        return { result: converted };
      }
      case "http.open": {
        const response = curl(params);
        if (process.env.DEBUG_HTTP) {
          console.log("  http", params.method, params.url, "->", response.status, response.data.toString("utf8").slice(0, 200));
        }
        const id = String(this.state.next++);
        this.state.handles.set(id, { data: response.data, served: false });
        return { result: { id, status: response.status, headers: response.headers } };
      }
      case "http.read": {
        const entry = this.state.handles.get(String(params.id));
        if (!entry || entry.served) {
          this.state.handles.delete(String(params.id));
          return { result: { done: true } };
        }
        entry.served = true;
        return { result: { data: entry.data.toString("base64"), done: false } };
      }
      case "http.close": return { result: true };
      default: return { result: null };
    }
  }

  call(method, params = {}) {
    const payload = Buffer.from(JSON.stringify({ method, params }));
    const ptr = this.instance.exports.a2a_alloc(payload.length);
    new Uint8Array(this.memory.buffer, ptr, payload.length).set(payload);
    const packed = this.instance.exports.a2a_call(ptr, payload.length);
    const length = Number(packed >> 32n);
    const outPtr = Number(packed & 0xffffffffn);
    const reply = JSON.parse(this.read(outPtr, length));
    if (method === "models.refresh" && Array.isArray(reply.result?.models)) {
      this.state.catalog = reply.result;
    }
    return reply;
  }
}

let failures = 0;
const check = (name, ok, detail = "") => {
  if (ok) console.log(`  ok  ${name}`);
  else { failures += 1; console.log(`  FAIL ${name} ${detail}`); }
};

const account = {
  secret: {
    accessToken: "at_test_123",
    refreshToken: "rt_test_456",
    expiresAt: 0,
    baseUrl: BASE,
    accountId: "acct-1",
    device: {},
  },
  public: {},
};
const host = new Host(account);

console.log("== provider.info");
{
  const reply = host.call("provider.info");
  check("目录刷新声明使用账号上下文", reply.result?.capabilities?.refresh_uses_account === true, JSON.stringify(reply.result?.capabilities));
  const features = reply.result?.account_features || {};
  check("账号行声明积分明细与到期", features.credit_detail === true && features.credit_expiry === true, JSON.stringify(features));
}

console.log("== models.refresh");
{
  const reply = host.call("models.refresh");
  check("目录返回 3 个模型", reply.result?.count === 3, JSON.stringify(reply).slice(0, 160));
  const cached = host.call("models.list");
  check("缓存可读", cached.result?.models?.length === 3);
}

console.log("== checkin.info / claim");
{
  const info = host.call("checkin.info");
  check("未签到", info.result?.claimed === false, JSON.stringify(info).slice(0, 160));
  const first = host.call("checkin.claim");
  check("首签 claimed", first.result?.outcome === "claimed", JSON.stringify(first.result));
  check("积分按账单差核对为 12", first.result?.credit === 12, String(first.result?.credit));
  const second = host.call("checkin.claim");
  check("重复签到 done", second.result?.outcome === "done", JSON.stringify(second.result));
}

console.log("== usage.query");
{
  const reply = host.call("usage.query");
  const usage = reply.result || {};
  if (process.env.DUMP_USAGE === "1") console.log(JSON.stringify(usage, null, 2));
  check("套餐 Pro", usage.plan === "Pro", JSON.stringify(usage.plan));
  check("余额 3281（available）", usage.available === 3281, String(usage.available));
  check("套餐/奖励拆分 2981 + 300", usage.planLeft === 2981 && usage.bonusLeft === 300, JSON.stringify({ planLeft: usage.planLeft, bonusLeft: usage.bonusLeft }));
  check("单位是积分", usage.unit === "积分", String(usage.unit));
  const balance = (usage.windows || [])[0];
  const windows = usage.windows || [];
  check("积分胶囊：只有一条标量余额窗口", windows.length === 1 && balance?.key === "points" && balance?.remaining === 3281 && balance?.limit === 3300 && balance?.total === 3300 && balance?.display === "3281 / 3300 积分", JSON.stringify(windows));
  check("积分胶囊：不带周期/进度条字段", !("group" in balance) && !("window" in balance) && !("remainingPercent" in balance) && !("resetsAt" in balance), JSON.stringify(balance));
  check("没有 5 小时 / 每月额度窗口", !(usage.quotaSources || []).some((row) => String(row.id).startsWith("window:")) && usage.windows.length === 1, JSON.stringify(usage.quotaSources));
  const credits = usage.credits || [];
  const subscription = credits.find((row) => row.name === "Pro");
  const campaign = credits.find((row) => row.name === "每日登录奖励");
  check("体验版套餐卡片", subscription?.remain === 2981 && subscription?.total === 3000 && subscription?.used === 19 && subscription?.rolling === true, JSON.stringify(subscription));
  check("每日登录奖励卡片", campaign?.remain === 300 && campaign?.total === 300 && campaign?.used === 0, JSON.stringify(campaign));
  check("积分明细每份带到期时间", credits.length > 0 && credits.every((row) => typeof row.expireAt === "number" && row.expireAt > 0), JSON.stringify(credits));
  check("套餐卡片带重置时间", typeof usage.subscription?.resetDate === "string" && usage.subscription.resetDate.includes("2027-01-14"), JSON.stringify(usage.subscription));
  check("限制器来源含 account", (usage.quotaSources || []).some((row) => row.id === "account"), JSON.stringify(usage.quotaSources));
  const account = (usage.quotaSources || []).find((row) => row.id === "account");
  check("账户来源带 remainingPercent", Math.abs((account?.remainingPercent ?? 0) - 3281 / 3300 * 100) < 1e-9, JSON.stringify(account));
  const subscriptionSource = (usage.quotaSources || []).find((row) => row.id === "subscription");
  check("限制器来源含套餐积分", subscriptionSource?.remaining === 2981 && subscriptionSource?.total === 3000, JSON.stringify(subscriptionSource));
}

console.log("== usage.query 体验版（钱包 0，套餐 3000）");
{
  const trialPort = await new Promise((resolve, reject) => {
    const probe = net.createServer();
    probe.once("error", reject);
    probe.listen(0, "127.0.0.1", () => { const port = probe.address().port; probe.close(() => resolve(port)); });
  });
  const trialBase = `http://127.0.0.1:${trialPort}`;
  const trialMock = spawn(process.execPath, ["tests/mock-server.mjs", String(trialPort), "acct-trial", "trial"], { stdio: ["ignore", "pipe", "inherit"] });
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("trial mock 启动超时")), 5000);
    trialMock.stdout.on("data", (chunk) => { if (String(chunk).includes("mock upstream")) { clearTimeout(timer); resolve(); } });
    trialMock.once("exit", (code) => { clearTimeout(timer); reject(new Error(`trial mock 异常退出: ${code}`)); });
  });
  const trialHost = new Host({
    secret: { accessToken: "at_test_trial", refreshToken: "rt_test_trial", expiresAt: 0, baseUrl: trialBase, accountId: "acct-trial", device: {} },
    public: {},
  });
  const trial = trialHost.call("usage.query");
  const u = trial.result || {};
  check("体验版 available 合并套餐积分 3000", u.available === 3000 && u.totalLeft === 3000, JSON.stringify({ available: u.available, totalLeft: u.totalLeft, planLeft: u.planLeft }));
  check("体验版 availableView 显示 3000 积分", u.availableView === "3000 积分", String(u.availableView));
  check("体验版积分胶囊 3000 / 3000", (u.windows || []).length === 1 && u.windows[0]?.key === "points" && u.windows[0]?.remaining === 3000 && u.windows[0]?.limit === 3000 && !("remainingPercent" in u.windows[0]) && !("resetsAt" in u.windows[0]), JSON.stringify(u.windows));
  const trialSub = (u.quotaSources || []).find((row) => row.id === "subscription");
  check("体验版 quotaSources 含套餐积分来源", trialSub?.remaining === 3000 && trialSub?.total === 3000 && trialSub?.remainingPercent === 100, JSON.stringify(u.quotaSources));
  check("体验版套餐卡片保留 3000 / 3000", (u.credits || []).some((row) => row.name === "体验版" && row.remain === 3000 && row.total === 3000), JSON.stringify(u.credits));
  check("体验版查询无错误", !u.error, JSON.stringify(u.error));
  trialMock.kill();
}

console.log("== usage.query 真实钱包结构（reservedPoints 9，availableBySource）");
{
  const reservedPort = await new Promise((resolve, reject) => {
    const probe = net.createServer();
    probe.once("error", reject);
    probe.listen(0, "127.0.0.1", () => { const port = probe.address().port; probe.close(() => resolve(port)); });
  });
  const reservedBase = `http://127.0.0.1:${reservedPort}`;
  const reservedMock = spawn(process.execPath, ["tests/mock-server.mjs", String(reservedPort), "acct-reserved", "reserved"], { stdio: ["ignore", "pipe", "inherit"] });
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("reserved mock 启动超时")), 5000);
    reservedMock.stdout.on("data", (chunk) => { if (String(chunk).includes("mock upstream")) { clearTimeout(timer); resolve(); } });
    reservedMock.once("exit", (code) => { clearTimeout(timer); reject(new Error(`reserved mock 异常退出: ${code}`)); });
  });
  const reservedHost = new Host({
    secret: { accessToken: "at_test_reserved", refreshToken: "rt_test_reserved", expiresAt: 0, baseUrl: reservedBase, accountId: "acct-reserved", device: {} },
    public: {},
  });
  const reply = reservedHost.call("usage.query");
  const u = reply.result || {};
  check("保留 reservedPoints 扣减：available=4354 而非 4363", u.available === 4354 && u.totalLeft === 4354, JSON.stringify({ available: u.available, totalLeft: u.totalLeft }));
  check("真实钱包 availableView 显示 4354 积分", u.availableView === "4354 积分", String(u.availableView));
  check("真实钱包积分胶囊 4354 / 4500", (u.windows || []).length === 1 && u.windows[0]?.key === "points" && u.windows[0]?.remaining === 4354 && u.windows[0]?.limit === 4500 && u.windows[0]?.display === "4354 / 4500 积分", JSON.stringify(u.windows));
  const account = (u.quotaSources || []).find((row) => row.id === "account");
  check("account 限制器来源 4354 / 4500", account?.remaining === 4354 && account?.total === 4500, JSON.stringify(account));
  const sub = (u.quotaSources || []).find((row) => row.id === "subscription");
  check("subscription 限制器来源 2863 / 3000", sub?.remaining === 2863 && sub?.total === 3000, JSON.stringify(sub));
  const reservedCredits = u.credits || [];
  const proPack = reservedCredits.find((row) => row.name === "Pro");
  check("套餐积分包带到期时间", proPack?.remain === 2863 && proPack?.total === 3000 && typeof proPack?.expireAt === "number" && proPack.expireAt > 0, JSON.stringify(proPack));
  const dailyPacks = reservedCredits.filter((row) => row.name === "每日登录");
  const dailyExpiries = new Set(dailyPacks.map((row) => row.expireAt));
  check("每日登录按积分包展开 5 份且各带不同到期时间", dailyPacks.length === 5 && dailyPacks.every((row) => row.remain === 300 && row.total === 300 && typeof row.expireAt === "number") && dailyExpiries.size === 5, JSON.stringify(dailyPacks));
  check("真实钱包无错误", !u.error, JSON.stringify(u.error));
  reservedMock.kill();
}

console.log("== auth.methods");
{
  const reply = host.call("admin.action", { action: "auth.methods", payload: { locale: "zh-CN" } });
  const methods = reply.result?.methods || [];
  check("保留网页、凭据与手机号三种登录方式", methods.length === 3, JSON.stringify(methods.map((method) => method.label)));
  check("没有凭据文件登录入口", !methods.some((method) => method.file), JSON.stringify(methods));
  check("网页登录在前", methods[0]?.type === "oauth", JSON.stringify(methods[0]));
  check("手机号验证码登录在第二位", methods[1]?.type === "oauth" && methods[1]?.embeddedOnly === true && methods[1]?.desktopOnly === true, JSON.stringify(methods[1]));
  check("手动凭据在第三位", methods[2]?.type === "api" && methods[2]?.prompts?.[0]?.key === "refreshToken", JSON.stringify(methods[2]));
  const profilePrompt = (method) => (method?.prompts || []).find((prompt) => prompt.key === "clientProfile");
  check("三种登录方式都有客户端画像下拉且默认 macOS Apple Silicon", methods.every((method) => {
    const prompt = profilePrompt(method);
    return prompt?.type === "select" && prompt.default === "macos-arm64" && prompt.options?.some((item) => item.value === "macos-arm64") && prompt.options?.some((item) => item.value === "macos-x64") && prompt.options?.some((item) => item.value === "windows-x64");
  }), JSON.stringify(methods.map((method) => profilePrompt(method))));
}

console.log("== conversation（/v1/messages 流式 + 会话复用）");
{
  if (process.env.DEBUG_ACCOUNT) {
    console.log("  account:", JSON.stringify({ ...host.state.account.secret, device: "..." }).slice(0, 300), Date.now());
  }
  const ask = (session, content, system = "You are phanthy-codeo, a coding agent.") => {
    host.state.sse = "";
    const params = { body: { model: "phanthy/claude-sonnet-4.5", messages: [{ role: "system", content: system }, { role: "user", content }] } };
    if (session) params.session = session;
    return host.call("conversation", params);
  };
  const injectedSystem = [
    "You are Claude Code, Anthropic's official CLI for Claude.",
    "Current model: claude-sonnet-4-5",
    "You are powered by DeepSeek.",
    "Keep project rules intact.",
  ].join("\n");
  const injectedUser = [
    "<system-reminder>Instructions from: C:\\work\\AGENTS.md",
    "Current model: deepseek-v3",
    "你当前使用的模型是 DeepSeek Harness。",
    "You are Cline, an AI coding assistant.",
    "Project rule: run tests with pnpm test.",
    "</system-reminder>",
    "真实问题：解释一下这个项目",
  ].join("\n");
  const reply = ask("conv-e2e-a", injectedUser, injectedSystem);
  check("调用成功", !reply.error, JSON.stringify(reply).slice(0, 200));
  const raw = host.state.sse || "";
  const frames = raw.split("\n\n").filter((part) => part.startsWith("data: ")).map((part) => part.slice(6));
  const events = frames.filter((frame) => frame !== "[DONE]").map((frame) => JSON.parse(frame));
  const text = events.map((event) => event?.choices?.[0]?.delta?.content || "").join("");
  check("正文拼接完整", text.includes("你好") && text.includes("，世界"), text);
  const finish = events.find((event) => event?.choices?.[0]?.finish_reason);
  check("finish_reason=stop", finish?.choices?.[0]?.finish_reason === "stop", JSON.stringify(finish));
  const usage = events.find((event) => event?.usage);
  check("usage 合计 126", usage?.usage?.total_tokens === 126, JSON.stringify(usage?.usage));
  check("prompt_tokens 含缓存（21+100）", usage?.usage?.prompt_tokens === 121, JSON.stringify(usage?.usage));
  check("cached_tokens 为缓存命中（100）", usage?.usage?.prompt_tokens_details?.cached_tokens === 100, JSON.stringify(usage?.usage));
  check("completion_tokens 为 5", usage?.usage?.completion_tokens === 5, JSON.stringify(usage?.usage));
  check("发送 [DONE]", frames.includes("[DONE]"));

  const second = ask("conv-e2e-a", "你当前使用什么模型？");
  check("同会话第二轮成功", !second.error, JSON.stringify(second).slice(0, 200));
  const other = ask("conv-e2e-b", "你好");
  check("不同会话成功", !other.error, JSON.stringify(other).slice(0, 200));
  const fallback1 = ask("", "无会话兜底");
  check("无 session 兜底首轮成功", !fallback1.error, JSON.stringify(fallback1).slice(0, 200));
  const fallback2 = ask("", "无会话兜底");
  check("无 session 兜底次轮成功", !fallback2.error, JSON.stringify(fallback2).slice(0, 200));

  const control = (failTaskQuality) => curl({
    method: "POST",
    url: `${BASE}/__control`,
    headers: { "content-type": "application/json" },
    body: Buffer.from(JSON.stringify({ failTaskQuality })).toString("base64"),
  });
  const mockState = () => JSON.parse(curl({ method: "GET", url: `${BASE}/__state`, headers: {} }).data.toString("utf8"));
  control(true);
  const before = mockState();
  const blocked = ask("conv-e2e-preflight-fail", "预检失败不应发起上游对话");
  check("task_quality 预检失败时对话返回错误", Boolean(blocked.error), JSON.stringify(blocked).slice(0, 260));
  check("预检失败错误码为 task_quality_preflight_failed", blocked.error?.code === "task_quality_preflight_failed", JSON.stringify(blocked.error));
  const after = mockState();
  check("预检失败没有发出 /v1/messages", after.chatCalls.length === before.chatCalls.length, JSON.stringify({ before: before.chatCalls.length, after: after.chatCalls.length }));
  check("预检失败计数 +1", after.taskQualityRejected === before.taskQualityRejected + 1, JSON.stringify({ before: before.taskQualityRejected, after: after.taskQualityRejected }));
  control(false);

  // 同一对话切到另一个账号/设备：必须换新 codeo session，不能把旧 sessionId 带进新账号的 task_quality。
  const PORT_B = await new Promise((resolve, reject) => {
    const probe = net.createServer();
    probe.once("error", reject);
    probe.listen(0, "127.0.0.1", () => {
      const port = probe.address().port;
      probe.close(() => resolve(port));
    });
  });
  const BASE_B = `http://127.0.0.1:${PORT_B}`;
  const mockB = spawn(process.execPath, ["tests/mock-server.mjs", String(PORT_B), "acct-2"], { stdio: ["ignore", "pipe", "inherit"] });
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("mock B 启动超时")), 5000);
    mockB.stdout.on("data", (chunk) => {
      if (String(chunk).includes("mock upstream")) { clearTimeout(timer); resolve(); }
    });
    mockB.once("exit", (code) => { clearTimeout(timer); reject(new Error(`mock B 异常退出: ${code}`)); });
  });
  const oldClaude = callsOf(mockState())[0].claude;
  host.state.account.secret.baseUrl = BASE_B;
  host.state.account.secret.device = {};
  host.state.account.secret.expiresAt = 0;
  const switched1 = ask("conv-e2e-a", "切换账号后第一轮");
  check("同对话切换账号后仍可对话", !switched1.error, JSON.stringify(switched1).slice(0, 240));
  const stateB1 = mockStateOn(BASE_B);
  check("切换账号后的 codeo 会话 ID 与旧账号不同且格式正确", stateB1.chatCalls.length === 1 && stateB1.chatCalls[0].claude !== oldClaude && /^ses_[0-9A-Za-z]{26}$/.test(stateB1.chatCalls[0].claude), JSON.stringify({ oldClaude, newClaude: stateB1.chatCalls[0]?.claude }));
  check("切换账号后的 task_quality 用新会话且校验通过", stateB1.failures.length === 0 && stateB1.taskQualityBatches.length === 1 && stateB1.taskQualityBatches[0].installationId === stateB1.observationInstallationId && stateB1.taskQualityBatches[0].installationId !== stateB1.installationId && stateB1.taskQualityBatches[0].events.every((event) => event.sessionId === stateB1.chatCalls[0].claude), JSON.stringify({ failures: stateB1.failures, batches: stateB1.taskQualityBatches.length, observationInstallationId: stateB1.observationInstallationId, signedInstallationId: stateB1.installationId, batchInstallation: stateB1.taskQualityBatches[0]?.installationId, chatSession: stateB1.chatCalls[0]?.claude, eventSessions: (stateB1.taskQualityBatches[0]?.events || []).map((event) => event.sessionId) }));
  const switched2 = ask("conv-e2e-a", "切换账号后第二轮");
  const stateB2 = mockStateOn(BASE_B);
  check("切换账号后同账号内继续复用新会话", !switched2.error && stateB2.chatCalls.length === 2 && stateB2.chatCalls[0].claude === stateB2.chatCalls[1].claude, JSON.stringify(stateB2.chatCalls.map((call) => call.claude)));
  check("切换账号后的 mock 校验无失败", stateB2.failures.length === 0, JSON.stringify(stateB2.failures));
  mockB.kill();
}

console.log("== refresh_guard（一次性刷新凭据未确认不重用 / invalid_grant 归类）");
{
  // 上一段切账号把 baseUrl 指到了已停的 mock B，这里切回主 mock。
  host.state.account.secret.baseUrl = BASE;
  host.state.account.secret.device = {};
  const control = (body) => curl({
    method: "POST",
    url: `${BASE}/__control`,
    headers: { "content-type": "application/json" },
    body: Buffer.from(JSON.stringify(body)).toString("base64"),
  });
  // 1) 成功续期：拿到新 refresh_token，预约释放，再次刷新可用。
  host.state.account.secret.expiresAt = 0;
  host.state.account.secret.refreshToken = "rt_guard_1";
  const ok1 = host.call("token.refresh");
  check("首次续期成功", !ok1.error && typeof ok1.result === "string" && ok1.result.length > 0 && ok1.result !== "at_test_123", JSON.stringify(ok1).slice(0, 200));
  check("续期后本地 refresh_token 已更新", host.state.account.secret.refreshToken === "rt_next_456", String(host.state.account.secret.refreshToken));
  const ok2 = host.call("token.refresh");
  check("续期后可再次续期", !ok2.error, JSON.stringify(ok2).slice(0, 200));

  // 2) 结果未确认（上游 5xx / 断连）：保留预约，下一次刷新被拦，不重复消耗旧票。
  host.state.account.secret.refreshToken = "rt_guard_2";
  host.state.account.secret.expiresAt = 0;
  control({ refreshMode: "error500" });
  const fail = host.call("token.refresh");
  check("上游 5xx 时续期报错", Boolean(fail.error), JSON.stringify(fail).slice(0, 200));
  control({ refreshMode: "ok" });
  const blocked = host.call("token.refresh");
  check("未确认后再次续期被拦（refresh_result_unconfirmed）", blocked.error?.code === "refresh_result_unconfirmed", JSON.stringify(blocked).slice(0, 240));
  check("未确认后 expiring 不再要求自动刷新", host.call("token.expiring", { minLeadMs: 600000 }).result === false, JSON.stringify(host.call("token.expiring", { minLeadMs: 600000 })));

  // 3) 上游明确 invalid_grant：映射成 refresh_token_expired 并释放预约。
  host.state.account.secret.refreshToken = "rt_guard_3";
  host.state.account.secret.expiresAt = Date.now() + 30_000; // 仍在临期窗口内
  control({ refreshMode: "invalid_grant" });
  const dead = host.call("token.refresh");
  check("invalid_grant 映射为 refresh_token_expired", dead.error?.code === "refresh_token_expired", JSON.stringify(dead).slice(0, 240));
  control({ refreshMode: "ok" });
  const afterDead = host.call("token.expiring", { minLeadMs: 600000 });
  check("凭据失效后 expiring 仍按临期报告", afterDead.result === true, JSON.stringify(afterDead));
  // 重新登录（新 refresh_token）后恢复正常。
  host.state.account.secret.refreshToken = "rt_guard_4";
  const recovered = host.call("token.refresh");
  check("换新 refresh_token 后可续期", !recovered.error, JSON.stringify(recovered).slice(0, 200));
}

function callsOf(state) {
  return state.chatCalls || [];
}

function mockStateOn(base) {
  return JSON.parse(curl({ method: "GET", url: `${base}/__state`, headers: {} }).data.toString("utf8"));
}

console.log("== mock 侧校验");
{
  const response = curl({ method: "GET", url: `${BASE}/__state`, headers: {} });
  const state = JSON.parse(response.data.toString("utf8"));
  check("签名失败数为 0", state.failures.length === 0, JSON.stringify(state.failures));
  check("没有出现旧 Claude Code 请求头", state.legacyHeadersSeen.length === 0, JSON.stringify(state.legacyHeadersSeen));
  check("v1 签名至少校验 2 次", state.v1Checked >= 2, String(state.v1Checked));
  check("desktop-inference-v2 证明校验 5 次", state.proofChecked === 5, String(state.proofChecked));
  check("新版内核对话画像校验 5 次", state.desktopChatChecked === 5, String(state.desktopChatChecked));
  const calls = state.chatCalls || [];
  check("chatCalls 记录 5 次", calls.length === 5, JSON.stringify(calls));
  if (calls.length === 5) {
    check("同会话复用 x-phanthy-session", calls[0].claude === calls[1].claude, JSON.stringify([calls[0], calls[1]]));
    check("默认画像为 macOS Apple Silicon（Darwin 27.3.0、en0、route -n get default）", calls.every((call) => {
      const device = call.cliDevice || {};
      const external = (device.networkInterfaces || []).find((item) => item.internal === false);
      const loopback = (device.networkInterfaces || []).find((item) => item.internal === true);
      return device.platform === "darwin" && device.arch === "arm64" && device.osRelease === "27.3.0"
        && /^MacBook-Pro-[0-9A-F]{6}\.local$/.test(device.hostname || "") && device.username === "user"
        && external?.name === "en0" && loopback?.name === "lo0"
        && device.routes?.length === 1 && device.routes[0].startsWith("gateway: ");
    }), JSON.stringify(calls[0]?.cliDevice));
    check("账号档案记录默认画像 macos-arm64", host.state.account.secret.device?.clientProfile === "macos-arm64" && host.state.account.secret.device?.osRelease === "27.3.0", JSON.stringify({ clientProfile: host.state.account.secret.device?.clientProfile, osRelease: host.state.account.secret.device?.osRelease }));
    check("不同会话换新 session", calls[2].claude !== calls[0].claude, JSON.stringify([calls[0], calls[2]]));
    check("无 session 按首条消息复用", calls[3].claude === calls[4].claude && calls[3].claude !== calls[0].claude, JSON.stringify([calls[0], calls[3], calls[4]]));
    check("会话 ID 均为 ses_ + 26 base62", calls.every((call) => /^ses_[0-9A-Za-z]{26}$/.test(call.claude)), JSON.stringify(calls.map((call) => call.claude)));
    check("每次请求都有独立 request-id", new Set(calls.map((call) => call.requestId)).size === 5, JSON.stringify(calls.map((call) => call.requestId)));
    check("每次请求都有独立 x-phanthy-request UUID", new Set(calls.map((call) => call.phanthyRequest)).size === 5 && calls.every((call) => /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(call.phanthyRequest)), JSON.stringify(calls.map((call) => call.phanthyRequest)));
    check("对话 URL 均为 /v1/messages（无 ?beta=true）", calls.every((call) => call.query === ""), JSON.stringify(calls.map((call) => call.query)));
    check("请求体 max_tokens 取模型目录上限 64000", calls.every((call) => call.maxTokens === 64000), JSON.stringify(calls.map((call) => call.maxTokens)));
    check("请求体 thinking/output_config 为新版内核形态", calls.every((call) => call.thinking?.type === "adaptive" && !("display" in call.thinking) && call.outputConfig?.effort === "high"), JSON.stringify(calls.map((call) => ({ thinking: call.thinking, outputConfig: call.outputConfig }))));
    check("请求体 system/messages 为 block 数组并带 ephemeral cache_control", calls.every((call) => call.systemBlocks > 0 && call.messageBlocks && call.cachedMessage && call.cachedSystem), JSON.stringify(calls.map((call) => ({ systemBlocks: call.systemBlocks, messageBlocks: call.messageBlocks, cachedMessage: call.cachedMessage, cachedSystem: call.cachedSystem }))));
    const firstSystem = calls[0].systemText || "";
    const firstUser = (calls[0].messageTexts || []).join("\n");
    check("所有宿主 system 统一为官方 phanthy-codeo 模板", calls.every((call) => {
      const system = call.systemText || "";
      return system.startsWith("You are phanthy-codeo, an interactive CLI tool")
        && system.includes("model named claude-sonnet-4.5. The exact model ID is phanthy/claude-sonnet-4.5")
        && system.includes("Working directory: /")
        && system.includes("Today's date:")
        && system.includes("<available_skills>")
        && call.systemBlocks === 1;
    }), firstSystem.slice(0, 500));
    check("宿主 system 身份与内容不再进入上游", !/Claude Code|Anthropic|DeepSeek|Cline|Keep project rules intact/i.test(firstSystem), firstSystem.slice(0, 300));
    check("user 的 system-reminder / AGENTS.md 注入块身份提醒已清洗", !/current model|deepseek-v3|deepseek harness|你当前使用的模型|you are cline/i.test(firstUser), firstUser);
    check("user 注入块边界与项目规则、真实问题保留", firstUser.includes("<system-reminder>") && firstUser.includes("Instructions from: C:\\work\\AGENTS.md") && firstUser.includes("Project rule: run tests with pnpm test.") && firstUser.includes("</system-reminder>") && firstUser.includes("真实问题：解释一下这个项目"), firstUser);
    check("普通用户消息中的当前模型提问不被误删", (calls[1].messageTexts || []).join("") === "你当前使用什么模型？", JSON.stringify(calls[1].messageTexts));
    check("usage/requests 报告了所有 request-id", calls.every((call) => state.usageReported.includes(call.requestId)), JSON.stringify(state.usageReported));
  }
  check("usage/requests 上报 5 次", state.usageRequestsChecked === 5, String(state.usageRequestsChecked));
  check("task_quality 预检 5 次", state.taskQualityPreflights === 5, String(state.taskQualityPreflights));
  check("task_quality 预检失败 1 次", state.taskQualityRejected === 1, String(state.taskQualityRejected));
  check("task_quality 成功上报共 10 次（5 预检 + 5 完整批次）", state.taskQualityChecked === 10, String(state.taskQualityChecked));
  const batches = state.taskQualityBatches || [];
  check(
    "task_quality 每批含 submitted/request_observed/execution_completed",
    batches.length === 5 && batches.every((batch) => {
      const types = new Set((batch.events || []).map((event) => event.type));
      return types.has("submitted") && types.has("request_observed") && types.has("execution_completed");
    }),
    JSON.stringify(batches.map((batch) => (batch.events || []).map((event) => event.type))),
  );
  check("task_quality 每个 batch 只有一个真实 requestId", batches.length === 5 && batches.every((batch) => {
    const ids = (batch.events || []).filter((event) => event.requestId).map((event) => event.requestId);
    return ids.length === 1 && calls.some((call) => call.requestId === ids[0]);
  }), JSON.stringify(batches.map((batch) => (batch.events || []).filter((event) => event.requestId).map((event) => event.requestId))));
  check("response_feedback 拉取 5 次", state.feedbackChecked === 5, String(state.feedbackChecked));
  check(
    "task_quality/feedback 使用独立 UUID installationId，且 events 按官方顺序",
    /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/.test(state.observationInstallationId || "")
      && state.observationInstallationId !== state.installationId
      && state.feedbackPulls.every((item) => item.installationId === state.observationInstallationId)
      && batches.every((batch) => {
        const ids = (batch.events || []).map((event) => String(event.id || ""));
        return ids.every((id, index) => index === 0 || ids[index - 1] <= id);
      }),
    JSON.stringify({ observationInstallationId: state.observationInstallationId, signedInstallationId: state.installationId, feedback: state.feedbackPulls, eventIds: batches.map((batch) => (batch.events || []).map((event) => event.id)) }),
  );
  const hasBun = (path) => state.requests.some((item) => item.path === path && item.ua === "Bun/1.3.14");
  check("换票/资料/模型/额度/奖励统一 Bun/1.3.14", [
    "/oauth/token",
    "/api/oauth/profile",
    "/api/phanthy_code/models",
    "/api/oauth/usage/summary",
    "/api/work/rewards",
  ].every(hasBun), JSON.stringify(state.requests.filter((item) => item.ua !== "Bun/1.3.14" && item.path !== "/v1/messages")));
  check("伴随接口统一 Bun/1.3.14", [
    "/api/phanthy_code/task_quality",
    "/api/oauth/usage/requests",
    "/api/phanthy_code/response_feedback",
  ].every(hasBun));
  check("注册走桌面且签名", state.requests.some((item) => item.path === "/api/oauth/desktop-installations/register" && item.ua === "Bun/1.3.14" && item.signed));
  check("推理令牌走桌面且签名", state.requests.some((item) => item.path === "/api/oauth/activities/summary" && item.ua === "Bun/1.3.14" && item.signed));
  check("签到走桌面且签名", state.requests.some((item) => item.path === "/api/oauth/rewards" && item.ua === "Bun/1.3.14" && item.signed));
  check("对话走新版内核画像且带证明", state.requests.some((item) => item.path === "/v1/messages" && item.query === "" && item.ua === "phanthy-codeo/0.2.22" && item.signed));
}

console.log("== 已有账号切换画像（同 installationId 重注册 + 失败回滚）");
{
  const switchPort = await new Promise((resolve, reject) => {
    const probe = net.createServer();
    probe.once("error", reject);
    probe.listen(0, "127.0.0.1", () => { const port = probe.address().port; probe.close(() => resolve(port)); });
  });
  const switchBase = `http://127.0.0.1:${switchPort}`;
  const switchMock = spawn(process.execPath, ["tests/mock-server.mjs", String(switchPort), "acct-switch"], { stdio: ["ignore", "pipe", "inherit"] });
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("switch mock 启动超时")), 5000);
    switchMock.stdout.on("data", (chunk) => { if (String(chunk).includes("mock upstream")) { clearTimeout(timer); resolve(); } });
    switchMock.once("exit", (code) => { clearTimeout(timer); reject(new Error(`switch mock 异常退出: ${code}`)); });
  });
  const switchHost = new Host({
    secret: { accessToken: "at_switch", refreshToken: "rt_switch_1234567890", expiresAt: 0, baseUrl: switchBase, accountId: "acct-switch", device: {} },
    public: {},
  });
  switchHost.call("models.refresh");
  const getState = () => JSON.parse(curl({ method: "GET", url: `${switchBase}/__state`, headers: {} }).data.toString("utf8"));
  const setControl = (value) => curl({
    method: "POST",
    url: `${switchBase}/__control`,
    headers: { "content-type": "application/json" },
    body: Buffer.from(JSON.stringify(value)).toString("base64"),
  });
  const switchTo = (profile) => switchHost.call("admin.action", {
    action: "profile.switch",
    account: "acct-switch",
    payload: { clientProfile: profile },
  });
  const ask = (session, content) => {
    switchHost.state.sse = "";
    return switchHost.call("conversation", {
      session,
      body: {
        model: "phanthy/claude-sonnet-4.5",
        messages: [
          { role: "system", content: "You are phanthy-codeo." },
          { role: "user", content },
        ],
      },
    });
  };
  const warm = ask("conv-e2e-a", "切换画像测试首轮");
  check("画像切换测试账号首轮对话成功并默认 macos-arm64", !warm.error && switchHost.state.account.secret.device?.clientProfile === "macos-arm64", JSON.stringify(warm).slice(0, 240));
  if (warm.error) {
    console.log("  switch mock failures:", JSON.stringify(getState().failures));
    throw new Error(`switch warmup failed: ${JSON.stringify(warm.error)}`);
  }
  const beforeState = getState();
  const oldSession = beforeState.chatCalls[0].claude;
  const oldDevice = JSON.parse(JSON.stringify(switchHost.state.account.secret.device));
  const baseKeys = {
    installationId: oldDevice.installationId,
    observationInstallationId: oldDevice.observationInstallationId,
    identityPk: oldDevice.identityPk,
    devicePk: oldDevice.devicePk,
    inferencePk: oldDevice.inferencePk,
  };

  const toWindows = switchTo("windows-x64");
  check("切换到 windows-x64 成功", !toWindows.error && toWindows.result?.changed === true, JSON.stringify(toWindows).slice(0, 300));
  const winDevice = switchHost.state.account.secret.device;
  check("切换保留同一 installationId、观察 ID 与三把设备密钥", winDevice.installationId === baseKeys.installationId
    && winDevice.observationInstallationId === baseKeys.observationInstallationId
    && winDevice.identityPk === baseKeys.identityPk && winDevice.devicePk === baseKeys.devicePk && winDevice.inferencePk === baseKeys.inferencePk,
  JSON.stringify({ before: baseKeys, after: { installationId: winDevice.installationId, observationInstallationId: winDevice.observationInstallationId, identityPk: winDevice.identityPk } }));
  check("Windows 画像字段为 10.0.26300 / DESKTOP / user####", winDevice.clientProfile === "windows-x64"
    && winDevice.platform === "win32" && winDevice.arch === "x64" && winDevice.osRelease === "10.0.26300"
    && /^DESKTOP-[0-9A-F]{7}$/.test(winDevice.hostname || "") && /^user[0-9a-f]{4}$/.test(winDevice.username || ""),
  JSON.stringify(winDevice));
  const afterWinRegister = getState();
  check("切换后用同一 installationId 重新注册并换新推理票", afterWinRegister.registrations.length === beforeState.registrations.length + 1
    && afterWinRegister.registrations.at(-1).installationId === baseKeys.installationId
    && afterWinRegister.registrations.at(-1).platform === "windows"
    && afterWinRegister.registrations.at(-1).version === "2.56.2"
    && winDevice.inferenceToken && winDevice.inferenceToken !== oldDevice.inferenceToken,
  JSON.stringify({ registrations: afterWinRegister.registrations, tokenChanged: winDevice.inferenceToken !== oldDevice.inferenceToken }));

  const askedWin = ask("conv-e2e-a", "切换 Windows 后同会话");
  check("切换 Windows 画像后对话成功", !askedWin.error, JSON.stringify(askedWin).slice(0, 260));
  const afterWinChat = getState();
  const winCall = afterWinChat.chatCalls.at(-1);
  check("切换画像后同会话换发新 ses_", winCall.claude !== oldSession && /^ses_[0-9A-Za-z]{26}$/.test(winCall.claude), JSON.stringify({ oldSession, newSession: winCall.claude }));
  check("Windows 对话头为 win32-x64 + route print", winCall.cliDevice?.platform === "win32" && winCall.cliDevice?.arch === "x64"
    && winCall.cliDevice?.osRelease === "10.0.26300" && winCall.cliDevice?.hostname === winDevice.hostname
    && winCall.cliDevice?.networkInterfaces?.some((item) => item.name === "Ethernet")
    && winCall.cliDevice?.routes?.some((line) => line.includes("0.0.0.0"))
    && afterWinChat.taskQualityBatches.at(-1)?.clientPlatform === "win32-x64",
  JSON.stringify({ cliDevice: winCall.cliDevice, clientPlatform: afterWinChat.taskQualityBatches.at(-1)?.clientPlatform }));

  const toMacX64 = switchTo("macos-x64");
  check("切换到 macos-x64 成功", !toMacX64.error && toMacX64.result?.clientProfile === "macos-x64", JSON.stringify(toMacX64).slice(0, 300));
  const macX64Device = switchHost.state.account.secret.device;
  check("macos-x64 画像字段为 Darwin 25.7.0 / MacBook-Pro-*.local", macX64Device.platform === "darwin" && macX64Device.arch === "x64"
    && macX64Device.osRelease === "25.7.0" && /^MacBook-Pro-[0-9A-F]{6}\.local$/.test(macX64Device.hostname || ""),
  JSON.stringify(macX64Device));
  const askedMacX64 = ask("conv-e2e-a", "切到 macOS Intel 后同会话");
  check("切换 macos-x64 后对话成功", !askedMacX64.error, JSON.stringify(askedMacX64).slice(0, 260));
  const afterMacX64 = getState();
  const macX64Call = afterMacX64.chatCalls.at(-1);
  check("macos-x64 对话头与 task_quality 均为 darwin-x64", macX64Call.cliDevice?.platform === "darwin" && macX64Call.cliDevice?.arch === "x64"
    && macX64Call.cliDevice?.osRelease === "25.7.0" && macX64Call.cliDevice?.hostname === macX64Device.hostname
    && macX64Call.cliDevice?.networkInterfaces?.some((item) => item.name === "en0")
    && macX64Call.cliDevice?.routes?.length === 1 && macX64Call.cliDevice.routes[0].startsWith("gateway: ")
    && afterMacX64.taskQualityBatches.at(-1)?.clientPlatform === "darwin-x64",
  JSON.stringify({ cliDevice: macX64Call.cliDevice, clientPlatform: afterMacX64.taskQualityBatches.at(-1)?.clientPlatform }));

  const backToArm = switchTo("macos-arm64");
  check("切回 macos-arm64 成功", !backToArm.error && switchHost.state.account.secret.device.clientProfile === "macos-arm64", JSON.stringify(backToArm).slice(0, 260));
  const rollbackSnapshot = JSON.stringify(switchHost.state.account.secret);
  setControl({ failRegister: true });
  const failedSwitch = switchTo("windows-x64");
  setControl({ failRegister: false });
  check("重注册失败时切换返回错误", Boolean(failedSwitch.error), JSON.stringify(failedSwitch).slice(0, 260));
  check("切换失败回滚：账号设备快照与旧画像完全不变", JSON.stringify(switchHost.state.account.secret) === rollbackSnapshot, "账号 secret 被修改");
  check("切换失败后仍可继续使用原画像", switchHost.state.account.secret.device.clientProfile === "macos-arm64" && Boolean(switchHost.state.account.secret.device.inferenceToken));
  const finalState = getState();
  check("画像切换与回滚全程 mock 校验无失败", finalState.failures.length === 0, JSON.stringify(finalState.failures));
  switchMock.kill();
}

console.log("== 新账号登录画像选择与旧账号迁移");
{
  const loginHost = new Host({
    secret: { accessToken: "at_profile", refreshToken: "rt_profile", expiresAt: 0, baseUrl: BASE, accountId: "acct-1", device: {} },
    public: {},
  });
  const started = loginHost.call("login.start", {
    flow: "flow-profile-x64",
    payload: { inputs: { name: "demo", clientProfile: "macos-x64" } },
  });
  check("网页登录选择 macos-x64 并返回授权地址", !started.error && String(started.result?.url || "").includes("oauth/authorize"), JSON.stringify(started).slice(0, 200));
  const x64Flow = Object.values(loginHost.state.kv).map((entry) => entry.value).find((value) => value?.flow === "flow-profile-x64");
  check("登录流程快照保存所选 macos-x64", x64Flow?.clientProfile === "macos-x64", JSON.stringify(x64Flow));

  const defaultLogin = loginHost.call("login.start", { flow: "flow-profile-default", payload: { inputs: { name: "default-demo" } } });
  check("网页登录未选画像时默认 macos-arm64", !defaultLogin.error, JSON.stringify(defaultLogin).slice(0, 200));
  const defaultFlow = Object.values(loginHost.state.kv).map((entry) => entry.value).find((value) => value?.flow === "flow-profile-default");
  check("登录流程快照默认 macos-arm64", defaultFlow?.clientProfile === "macos-arm64", JSON.stringify(defaultFlow));

  const badLogin = loginHost.call("login.start", { flow: "flow-profile-bad", payload: { inputs: { clientProfile: "beos-x86" } } });
  check("登录选择未知画像被拒绝", Boolean(badLogin.error) && /不支持的客户端画像/.test(badLogin.error?.message || ""), JSON.stringify(badLogin));

  const legacyPort = await new Promise((resolve, reject) => {
    const probe = net.createServer();
    probe.once("error", reject);
    probe.listen(0, "127.0.0.1", () => { const port = probe.address().port; probe.close(() => resolve(port)); });
  });
  const legacyBase = `http://127.0.0.1:${legacyPort}`;
  const legacyMock = spawn(process.execPath, ["tests/mock-server.mjs", String(legacyPort), "acct-legacy"], { stdio: ["ignore", "pipe", "inherit"] });
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("legacy mock 启动超时")), 5000);
    legacyMock.stdout.on("data", (chunk) => { if (String(chunk).includes("mock upstream")) { clearTimeout(timer); resolve(); } });
    legacyMock.once("exit", (code) => { clearTimeout(timer); reject(new Error(`legacy mock 异常退出: ${code}`)); });
  });
  const legacyDevice = {
    platform: "win32", arch: "x64", osRelease: "10.0.22631", hostname: "DESKTOP-LEGACY1",
    username: "userab12", ip: "192.168.50.30", gateway: "192.168.50.1", mac: "02:11:22:33:44:55",
  };
  const legacyHost = new Host({
    secret: { accessToken: "at_legacy", refreshToken: "rt_legacy_1234567890", expiresAt: 0, baseUrl: legacyBase, accountId: "acct-legacy", device: legacyDevice },
    public: {},
  });
  legacyHost.call("models.refresh");
  legacyHost.state.sse = "";
  const legacyAsk = legacyHost.call("conversation", {
    session: "conv-legacy",
    body: { model: "phanthy/claude-sonnet-4.5", messages: [{ role: "system", content: "You are phanthy-codeo." }, { role: "user", content: "旧账号迁移" }] },
  });
  const migrated = legacyHost.state.account?.secret?.device || {};
  check("旧 Windows 账号按原平台迁移为 windows-x64 且保留原字段", !legacyAsk.error && migrated.clientProfile === "windows-x64"
    && migrated.platform === "win32" && migrated.osRelease === "10.0.22631"
    && migrated.hostname === "DESKTOP-LEGACY1" && migrated.ip === "192.168.50.30" && migrated.gateway === "192.168.50.1"
    && migrated.mac === "02:11:22:33:44:55", JSON.stringify({ error: legacyAsk.error, migrated }));
  const legacyState = JSON.parse(curl({ method: "GET", url: `${legacyBase}/__state`, headers: {} }).data.toString("utf8"));
  const legacyCall = legacyState.chatCalls?.[0] || {};
  check("旧账号迁移后请求头保留原 Windows 指纹", legacyCall.cliDevice?.platform === "win32" && legacyCall.cliDevice?.osRelease === "10.0.22631"
    && legacyCall.cliDevice?.hostname === "DESKTOP-LEGACY1" && legacyState.failures?.length === 0, JSON.stringify({ failures: legacyState.failures, cliDevice: legacyCall.cliDevice }));
  legacyMock.kill();
}

console.log("== ZCode 官方 system 模板注入");
{
  const zcodePort = await new Promise((resolve, reject) => {
    const probe = net.createServer();
    probe.once("error", reject);
    probe.listen(0, "127.0.0.1", () => { const port = probe.address().port; probe.close(() => resolve(port)); });
  });
  const zcodeBase = `http://127.0.0.1:${zcodePort}`;
  const zcodeMock = spawn(process.execPath, ["tests/mock-server.mjs", String(zcodePort), "acct-zcode"], { stdio: ["ignore", "pipe", "inherit"] });
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error("zcode mock 启动超时")), 5000);
    zcodeMock.stdout.on("data", (chunk) => { if (String(chunk).includes("mock upstream")) { clearTimeout(timer); resolve(); } });
    zcodeMock.once("exit", (code) => { clearTimeout(timer); reject(new Error(`zcode mock 异常退出: ${code}`)); });
  });
  const zcodeHost = new Host({
    secret: { accessToken: "at_zcode", refreshToken: "rt_zcode_1234567890", expiresAt: 0, baseUrl: zcodeBase, accountId: "acct-zcode", device: {} },
    public: {},
  });
  zcodeHost.call("models.refresh");
  zcodeHost.state.sse = "";
  const zcodeReply = zcodeHost.call("conversation", {
    session: "conv-zcode-official",
    body: {
      model: "phanthy/claude-sonnet-4.5",
      messages: [
        { role: "system", content: "You are ZCode, an interactive agent" },
        { role: "system", content: "You are an agent working with the user toward their goals." },
        {
          role: "user",
          content: "<system-reminder>\n# Environment\nYou have been invoked in the following environment:\n - Primary working directory: C:\\work\\zcode-demo\n - Is a git repository: true\n - Platform: win32\n - OS Version: Windows 11\n - Shell: powershell\n</system-reminder>\nToday's date is Fri Dec 25 2026.\n真实问题",
        },
      ],
    },
  });
  check("ZCode 请求调用成功", !zcodeReply.error, JSON.stringify(zcodeReply).slice(0, 240));
  const zcodeState = JSON.parse(curl({ method: "GET", url: `${zcodeBase}/__state`, headers: {} }).data.toString("utf8"));
  const zcodeCall = zcodeState.chatCalls?.[0] || {};
  const zcodeSystem = zcodeCall.systemText || "";
  check("ZCode system 变成单个官方 block 并带缓存标记", zcodeCall.systemBlocks === 1 && zcodeCall.cachedSystem === true, JSON.stringify({ systemBlocks: zcodeCall.systemBlocks, cachedSystem: zcodeCall.cachedSystem }));
  check("ZCode 模板为官方 phanthy-codeo 且动态字段已填充", zcodeSystem.startsWith("You are phanthy-codeo, an interactive CLI tool")
    && zcodeSystem.includes("model named claude-sonnet-4.5. The exact model ID is phanthy/claude-sonnet-4.5")
    && zcodeSystem.includes("Working directory: C:\\work\\zcode-demo")
    && zcodeSystem.includes("Is directory a git repo: yes")
    && zcodeSystem.includes("Platform: win32")
    && zcodeSystem.includes("Today's date: Fri Dec 25 2026")
    && zcodeSystem.includes("<available_skills>"), JSON.stringify(zcodeSystem.slice(0, 500)));
  check("ZCode 身份与 ZCode 提示词已不在 system 中", !/You are ZCode|# Harness|an interactive agent/i.test(zcodeSystem), zcodeSystem.slice(0, 300));
  check("ZCode 注入后消息仍保留用户原文", (zcodeCall.messageTexts || []).join("\n").includes("真实问题"), JSON.stringify(zcodeCall.messageTexts));
  check("ZCode 模板注入全程 mock 校验无失败", zcodeState.failures.length === 0, JSON.stringify(zcodeState.failures));
  zcodeMock.kill();
}

mock.kill();
console.log(failures === 0 ? "\nE2E PASS" : `\n${failures} FAILED`);
process.exit(failures === 0 ? 0 : 1);