// 本地 mock：模拟 Phanthy 官网 OAuth 授权码 + 换票 + 资料接口（内置窗口抓 Cookie 登录）。
import http from "node:http";
import crypto from "node:crypto";

const port = Number(process.argv[2] || 18903);
const SESSION_COOKIE = "web-session-abc";

const stats = {
  oauthAuthorize: 0,
  oauthContinue: 0,
  token: 0,
  profile: 0,
  failures: [],
};
let lastChallenge = "";
let lastState = "";

function fail(message) {
  stats.failures.push(message);
}

function readBody(req) {
  return new Promise((resolve) => {
    const chunks = [];
    req.on("data", (chunk) => chunks.push(chunk));
    req.on("end", () => resolve(Buffer.concat(chunks)));
  });
}

function json(res, status, body, headers = {}) {
  const text = JSON.stringify(body);
  res.writeHead(status, {
    "content-type": "application/json",
    "content-length": Buffer.byteLength(text),
    ...headers,
  });
  res.end(text);
}

const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, `http://127.0.0.1:${port}`);
  const cookie = String(req.headers.cookie || "");

  if (url.pathname === "/oauth/authorize" && req.method === "GET") {
    stats.oauthAuthorize += 1;
    if (!cookie.includes(`phanthy_session=${SESSION_COOKIE}`)) fail(`/oauth/authorize 缺少登录会话 Cookie：${cookie}`);
    if (url.searchParams.get("code") !== "true") fail("/oauth/authorize 缺少 code=true");
    if (url.searchParams.get("client_id") !== "phanthy-code-cli") fail("/oauth/authorize client_id 不正确");
    if (url.searchParams.get("code_challenge_method") !== "S256") fail("/oauth/authorize 缺少 PKCE");
    lastChallenge = url.searchParams.get("code_challenge") || "";
    lastState = url.searchParams.get("state") || "";
    if (!lastChallenge || !lastState) fail("/oauth/authorize 缺少 code_challenge 或 state");
    res.writeHead(302, { location: "/oauth/authorize/continue?step=1" });
    res.end();
    return;
  }

  if (url.pathname === "/oauth/authorize/continue" && req.method === "GET") {
    stats.oauthContinue += 1;
    if (!cookie.includes(`phanthy_session=${SESSION_COOKIE}`)) fail("/oauth/authorize/continue 缺少登录会话 Cookie");
    const location = `https://code.phanthy.com/oauth/code/success?code=oauth-code-web&state=${encodeURIComponent(lastState)}`;
    res.writeHead(302, { location });
    res.end();
    return;
  }

  if (url.pathname === "/oauth/token" && req.method === "POST") {
    stats.token += 1;
    const form = new URLSearchParams((await readBody(req)).toString("utf8"));
    if (form.get("grant_type") !== "authorization_code") fail("token grant_type 不正确");
    if (form.get("code") !== "oauth-code-web") fail(`token code 不正确：${form.get("code")}`);
    if (form.get("client_id") !== "phanthy-code-cli") fail("token client_id 不正确");
    if (form.get("redirect_uri") !== "https://code.phanthy.com/oauth/code/success") fail("token redirect_uri 不正确");
    const verifier = form.get("code_verifier") || "";
    const computed = crypto.createHash("sha256").update(verifier).digest("base64url");
    if (!verifier || !lastChallenge || computed !== lastChallenge) {
      fail("PKCE code_verifier 与 code_challenge 不匹配");
      json(res, 400, { error: "invalid_grant", error_description: "PKCE mismatch" });
      return;
    }
    json(res, 200, {
      access_token: "access-web",
      refresh_token: "refresh-web",
      token_type: "Bearer",
      expires_in: 1800,
    });
    return;
  }

  if (url.pathname === "/api/oauth/profile" && req.method === "GET") {
    stats.profile += 1;
    if (req.headers.authorization !== "Bearer access-web") fail(`profile Authorization 不正确：${req.headers.authorization}`);
    json(res, 200, {
      account: { uuid: "acct-web-1", email: "web@example.com", name: "内置窗口用户" },
      organization: { name: "内置窗口组织" },
    });
    return;
  }

  if (url.pathname === "/__stats") {
    json(res, 200, stats);
    return;
  }

  json(res, 404, { error: `not found: ${req.method} ${url.pathname}` });
});

server.listen(port, "127.0.0.1", () => {
  console.log(`webview mock ready on ${port}`);
});