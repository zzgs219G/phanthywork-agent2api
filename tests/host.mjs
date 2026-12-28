// 最小 Agent2API 宿主模拟器：只实现插件在登录/元数据/口径判定路径上用到的宿主调用。
// 用途：验证 ABI、JSON 形状与登录 URL，不替代真实网关。
import fs from "node:fs";
import crypto from "node:crypto";

const WASM = process.argv[2] || "target/wasm32-unknown-unknown/release/agent2api_wasm_phanthy.wasm";
const module = new WebAssembly.Module(fs.readFileSync(WASM));

class Host {
  constructor(state = {}) {
    this.state = state;
    this.requests = [];
    this.stream = [];
    this.hostReply = null;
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
          this.hostReply = { ptr: out, len: bytes.length };
          return bytes.length;
        },
        read: (ptr, cap) => {
          const bytes = new Uint8Array(this.memory.buffer, this.hostReply.ptr, this.hostReply.len);
          new Uint8Array(this.memory.buffer, ptr, Math.min(cap, bytes.length)).set(bytes);
          return bytes.length;
        },
      },
    };
    this.instance = new WebAssembly.Instance(module, imports);
    this.memory = this.instance.exports.memory;
  }

  read(ptr, len) {
    return Buffer.from(new Uint8Array(this.memory.buffer, ptr, len)).toString("utf8");
  }

  dispatch({ method, params }) {
    switch (method) {
      case "clock.now":
        return { result: Date.now() };
      case "random.bytes":
        return { result: crypto.randomBytes(params.length).toString("base64") };
      case "lock.acquire":
        return { result: "lock-1" };
      case "lock.release":
        return { result: true };
      case "state.get": {
        const key = `${params.scope}:${params.conversation || params.session || ""}:${params.key}`;
        return {
          result: {
            revision: this.state[key]?.revision ?? 0,
            schema: params.schema,
            value: this.state[key]?.value ?? null,
            compatible: true,
          },
        };
      }
      case "state.compare_exchange": {
        const key = `${params.scope}:${params.conversation || params.session || ""}:${params.key}`;
        const current = this.state[key] ?? { revision: 0, value: null };
        if (current.revision !== params.revision) return { result: { updated: false } };
        this.state[key] = { revision: current.revision + 1, value: params.value };
        return { result: { updated: true } };
      }
      case "account.get":
        if (!this.state.account) return { error: { message: "没有账号" } };
        return { result: this.state.account };
      case "account.update":
        this.state.account = { secret: params.secret, public: params.public };
        return { result: { updated: true } };
      case "catalog.get":
        return { result: { models: [], meta: { remote: false, refreshed_at: 0 } } };
      case "stream.head":
        this.stream.push({ type: "head", status: params.status });
        return { result: true };
      case "stream.event":
        this.stream.push({ type: "event", data: params });
        return { result: true };
      case "stream.bytes":
        this.stream.push({ type: "bytes", data: params });
        return { result: true };
      default:
        if (method.startsWith("http.")) return { error: { message: "本用例不发起网络", code: "network" } };
        return { result: null };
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
function check(name, condition, detail = "") {
  if (condition) {
    console.log(`  ok  ${name}`);
  } else {
    failures += 1;
    console.log(`  FAIL ${name} ${detail}`);
  }
}

console.log("== init / metadata");
{
  const host = new Host();
  const reply = host.call("init");
  const meta = reply.result?.[0];
  check("init 返回数组", Array.isArray(reply.result));
  check("provider id", meta?.id === "phanthy", JSON.stringify(meta?.id));
  check("支持签到", meta?.capabilities?.checkin === true);
  check("支持网页登录", meta?.capabilities?.web_login === true);
  check("登录方式含 browser", meta?.login_methods?.some((m) => m.kind === "browser"));
  check("登录方式含 sms 内置窗口", meta?.login_methods?.some((m) => m.kind === "sms" && m.label.includes("内置窗口")));
  check("登录方式顺序为 browser/sms/token", meta?.login_methods?.map((m) => m.kind).join(",") === "browser,sms,token");
}

console.log("== auth.methods");
{
  const host = new Host();
  const reply = host.call("admin.action", { action: "auth.methods", provider: "phanthy", payload: { locale: "zh-CN" } });
  const methods = reply.result?.methods ?? [];
  check("三种登录方式", methods.length === 3, String(methods.length));
  check("默认粘贴完整回调地址", methods[0]?.callbackInput === "url");
  check("不声明托管回环", methods[0]?.loopbackTargets?.length === 0 && methods[0]?.captureCallback === false);
  check("第二项手机号登录为内置窗口 OAuth", methods[1]?.methodIndex === 1 && methods[1]?.type === "oauth"
    && methods[1]?.embeddedOnly === true && methods[1]?.desktopOnly === true && methods[1]?.browserMode === "plugin");
  check("手机号登录带客户端画像", methods[1]?.prompts?.some((p) => p.key === "clientProfile" && p.default === "macos-arm64"));
  check("第三项为粘贴 refresh_token", methods[2]?.methodIndex === 2 && methods[2]?.type === "api"
    && methods[2]?.prompts?.some((p) => p.key === "refreshToken"), JSON.stringify(methods[2]));
}

console.log("== login.start");
{
  const host = new Host();
  const reply = host.call("login.start", { flow: "flow-1", payload: { inputs: { name: "测试" } } });
  const url = reply.result?.url ?? "";
  check("返回授权地址", url.startsWith("https://code.phanthy.com/oauth/authorize?"), url.slice(0, 60));
  check("带 code=true", url.includes("code=true"));
  check("回调为官方完成页", url.includes("redirect_uri=https%3A%2F%2Fcode.phanthy.com%2Foauth%2Fcode%2Fsuccess"));
  check("PKCE S256", url.includes("code_challenge_method=S256") && url.includes("code_challenge="));
  check("state 复用宿主 flow", url.includes("state=flow-1"), url.slice(url.indexOf("state=")));
  check("不返回本机回环", !url.includes("127.0.0.1") && !url.includes("localhost"));
  check("声明粘贴完整回调地址", reply.result?.login_ui?.callbackInput === "url");
  check("声明会校验回调", reply.result?.login_ui?.validatesCallback === true);
}

console.log("== login.callback 无效输入");
{
  const host = new Host();
  const reply = host.call("login.callback", { code: "" });
  check("空输入报错", Boolean(reply.error?.message), JSON.stringify(reply));
}

console.log("== 宿主侧回调校验（复刻 host.rs:362-369）");
{
  const flow = "login_" + "a".repeat(64);
  const full = new URL(`https://code.phanthy.com/oauth/code/success?code=abc&state=${flow}`);
  check("完整地址能过宿主校验", full.searchParams.getAll("state")[0] === flow);
  const fragment = new URL("http://127.0.0.1abc#xyz");
  check("code#state 没有 query，过不了宿主校验", fragment.searchParams.getAll("state").length !== 1);
}
console.log("== login.start 流程号在 payload 里");
{
  const host = new Host();
  const reply = host.call("login.start", { payload: { flow: "nested-flow-7", inputs: {} } });
  const url = reply.result?.url || "";
  check("嵌套 flow 也当 state", url.includes("state=nested-flow-7"), url);
}

console.log("== classify");
{
  const host = new Host();
  const quota = host.call("classify", { status: 429, body: { error: { message: "rate limited" } } });
  check("429 → quota_limited", quota.result?.kind === "quota_limited", JSON.stringify(quota.result));
  const auth = host.call("classify", { status: 401, body: { error: { message: "invalid_token" } } });
  check("401 → token_expired", auth.result?.kind === "token_expired");
  const fatal = host.call("classify", { status: 500, body: { error: { message: "boom" } } });
  check("500 → fatal 502", fatal.result?.kind === "fatal" && fatal.result?.status === 502);
  check("无业务码 → upstream_code=null", fatal.result?.upstream_code === null, JSON.stringify(fatal.result));
  const forbidden = host.call("classify", { status: 403, body: { error: { code: "", message: "拒绝" } } });
  check("403 空业务码可被宿主解析", forbidden.result?.kind === "fatal" && forbidden.result?.status === 403 && forbidden.result?.upstream_code === null, JSON.stringify(forbidden.result));
  const numeric = host.call("classify", { status: 403, body: { error: { code: 6004, message: "拒绝" } } });
  check("数字业务码转成 i64", numeric.result?.upstream_code === 6004, JSON.stringify(numeric.result));
}

console.log("== account.view / models.list / checkin.info");
{
  const host = new Host({
    account: {
      secret: { refreshToken: "rt_abcdef123456", accessToken: "at", expiresAt: Date.now() + 3600000, accountId: "uuid-1", email: "a@b.c" },
      public: {},
    },
  });
  const view = host.call("account.view", { secret: host.state.account.secret });
  check("view 有名字", typeof view.result?.name === "string" && view.result.name.length > 0);
  check("view 有 tokenTail", view.result?.tokenTail === "123456", String(view.result?.tokenTail));
  const models = host.call("models.list");
  check("models.list 结构", Array.isArray(models.result?.models));
  const checkin = host.call("checkin.info");
  check("checkin.info 无网络时优雅返回", Boolean(checkin.error) || checkin.result?.available === false, JSON.stringify(checkin).slice(0, 120));
}

console.log(failures === 0 ? "\nALL PASS" : `\n${failures} FAILED`);
process.exit(failures === 0 ? 0 : 1);