// 手机号登录（桌面内置窗口抓 Cookie）端到端：真实 wasm + 本地 mock 官网 OAuth。
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import crypto from "node:crypto";
import { spawn, execFileSync } from "node:child_process";

const WASM = process.argv[2] || "target/wasm32-unknown-unknown/release/agent2api_wasm_phanthy.wasm";
const PORT = 18903;
const MOCK_ORIGIN = "https://code.phanthy.com";

const mock = spawn(process.execPath, ["tests/webview-mock.mjs", String(PORT)], { stdio: ["ignore", "pipe", "inherit"] });
await new Promise((resolve) => mock.stdout.on("data", (chunk) => String(chunk).includes("webview mock ready") && resolve()));

function curl({ method, url, headers, body }) {
  const target = url.startsWith(MOCK_ORIGIN)
    ? `http://127.0.0.1:${PORT}${url.slice(MOCK_ORIGIN.length)}`
    : url;
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "a2a-webview-http-"));
  const headerFile = path.join(dir, "h.txt");
  const bodyFile = path.join(dir, "b.bin");
  const inputFile = path.join(dir, "in.bin");
  if (body) fs.writeFileSync(inputFile, Buffer.from(body, "base64"));
  const args = ["-sS", "-D", headerFile, "-o", bodyFile, "-X", method, "--max-time", "25", "-H", "Expect:", target];
  for (const [name, value] of Object.entries(headers || {})) args.push("-H", `${name}: ${value}`);
  if (body) args.push("--data-binary", `@${inputFile}`);
  execFileSync("curl.exe", args, { stdio: ["ignore", "ignore", "pipe"] });
  const rawHeaders = fs.readFileSync(headerFile, "utf8").split(/\r?\n/).filter(Boolean);
  const status = Number((rawHeaders[0].match(/\s(\d{3})\s/) || [])[1] || 0);
  const headersOut = {};
  const headersRaw = [];
  for (const line of rawHeaders.slice(1)) {
    const index = line.indexOf(":");
    if (index > 0) {
      const name = line.slice(0, index).trim().toLowerCase();
      const value = line.slice(index + 1).trim();
      headersOut[name] = value;
      headersRaw.push([name, value]);
    }
  }
  const data = fs.readFileSync(bodyFile);
  fs.rmSync(dir, { recursive: true, force: true });
  return { status, headers: headersOut, headers_raw: headersRaw, data };
}

class Host {
  constructor() {
    this.state = { kv: {}, next: 1, handles: new Map() };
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
      case "http.open": {
        const response = curl(params);
        const id = String(this.state.next++);
        this.state.handles.set(id, { data: response.data, served: false });
        return { result: { id, status: response.status, headers: response.headers, headers_raw: response.headers_raw } };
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
    return JSON.parse(this.read(outPtr, length));
  }
}

let failures = 0;
const check = (name, ok, detail = "") => {
  if (ok) console.log(`  ok  ${name}`);
  else { failures += 1; console.log(`  FAIL ${name} ${detail}`); }
};

try {
  const host = new Host();

  console.log("== 方式顺序与客户端画像");
  {
    const reply = host.call("admin.action", { action: "auth.methods", provider: "phanthy", payload: { locale: "zh-CN" } });
    const methods = reply.result?.methods ?? [];
    check("手机号登录在第二位", methods[1]?.label === "手机号验证码登录" && methods[1]?.methodIndex === 1);
    check("粘贴凭据在第三位", methods[2]?.methodIndex === 2 && methods[2]?.label.includes("refresh_token"));
    check("手机号登录带客户端画像选择", methods[1]?.prompts?.some((p) => p.key === "clientProfile"));
    check("手机号登录声明内置窗口", methods[1]?.embeddedOnly === true && methods[1]?.desktopOnly === true && methods[1]?.browserMode === "plugin");
    check("手机号登录不再用 SMS 字段", methods[1]?.sms === undefined && methods[1]?.type === "oauth");
  }

  console.log("== login.start 内置窗口");
  const start = host.call("login.start", {
    payload: { methodIndex: 1, mode: "embedded", locale: "zh-CN", inputs: { name: "手机号测试", clientProfile: "windows-x64" } },
  });
  const flow = start.result?.flow || "";
  check("返回内置窗口登录流程", flow.startsWith("phanthy_web_"), JSON.stringify(start));
  check("打开官方登录页", start.result?.url === "https://code.phanthy.com/login", JSON.stringify(start.result?.url));
  check("不跳系统浏览器", start.result?.external_browser === false && start.result?.poll_interval_ms === 0);
  check("内嵌窗口模式", start.result?.login_ui?.browserMode === "plugin", JSON.stringify(start.result?.login_ui));
  check("提示包含腾讯滑块", String(start.result?.instructions || "").includes("滑块"), start.result?.instructions);

  console.log("== login.start 边界");
  {
    const external = host.call("login.start", { payload: { methodIndex: 1, mode: "external", inputs: {} } });
    check("拒绝外部浏览器模式", Boolean(external.error?.message), JSON.stringify(external));
    const badProfile = host.call("login.start", { payload: { methodIndex: 1, mode: "embedded", inputs: { clientProfile: "linux-x64" } } });
    check("拒绝未知客户端画像", Boolean(badProfile.error?.message) && String(badProfile.error.message).includes("不支持的客户端画像"), JSON.stringify(badProfile));
  }

  console.log("== login.callback 来源校验");
  {
    const bad = host.call("login.callback", {
      flow,
      code: JSON.stringify({ origin: "https://evil.example.com", cookies: [{ name: "phanthy_session", value: "x" }], localStorage: {} }),
    });
    check("拒绝非官方来源", Boolean(bad.error?.message) && bad.error.message.includes("来源不匹配"), JSON.stringify(bad));
    const missing = host.call("login.callback", {
      flow,
      code: JSON.stringify({ origin: "https://code.phanthy.com", cookies: [], localStorage: {} }),
    });
    check("缺少会话 Cookie 报错", Boolean(missing.error?.message) && missing.error.message.includes("会话"), JSON.stringify(missing));
  }

  console.log("== login.callback 自动入账");
  {
    const capture = JSON.stringify({
      origin: "https://code.phanthy.com",
      cookies: [{ name: "phanthy_session", value: "web-session-abc", domain: "code.phanthy.com", path: "/" }],
      localStorage: {},
    });
    const reply = host.call("login.callback", { flow, code: capture });
    const account = reply.result?.account;
    check("回调完成", reply.result?.state === "done" && Boolean(account), JSON.stringify(reply).slice(0, 300));
    check("账号 identity 正确", account?.identity === "phanthy-acct-web-1", String(account?.identity));
    check("应用所选 Windows 画像", account?.secret?.device?.clientProfile === "windows-x64"
      && account?.secret?.device?.platform === "win32", JSON.stringify(account?.secret?.device ?? null).slice(0, 220));
    check("备注名生效", account?.public?.name === "手机号测试", String(account?.public?.name));
    const stats = await (await fetch(`http://127.0.0.1:${PORT}/__stats`)).json();
    check("完成 OAuth 授权", stats.oauthAuthorize === 1 && stats.oauthContinue === 1, JSON.stringify(stats));
    check("完成换票与资料", stats.token === 1 && stats.profile === 1, JSON.stringify(stats));
    check("mock 无校验失败", stats.failures.length === 0, JSON.stringify(stats.failures));
  }

  console.log("== 回调不可重放");
  {
    const replay = host.call("login.callback", {
      flow,
      code: JSON.stringify({ origin: "https://code.phanthy.com", cookies: [{ name: "phanthy_session", value: "web-session-abc" }], localStorage: {} }),
    });
    check("重复回调被拒绝", Boolean(replay.error?.message), JSON.stringify(replay));
  }

  console.log("== 取消清理");
  {
    const s = host.call("login.start", { payload: { methodIndex: 1, mode: "embedded", inputs: { clientProfile: "macos-arm64" } } });
    const cancel = host.call("login.cancel", { flow: s.result?.flow });
    check("取消成功", cancel.result?.state === "cancelled", JSON.stringify(cancel));
    const after = host.call("login.callback", {
      flow: s.result?.flow,
      code: JSON.stringify({ origin: "https://code.phanthy.com", cookies: [{ name: "phanthy_session", value: "web-session-abc" }], localStorage: {} }),
    });
    check("取消后回调被拒绝", Boolean(after.error?.message), JSON.stringify(after));
  }
} finally {
  mock.kill();
}

if (failures > 0) {
  console.error(`webview test failed: ${failures}`);
  process.exit(1);
}
console.log("ALL PASS");