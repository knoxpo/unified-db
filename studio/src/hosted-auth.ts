export const isHosted =
  typeof document !== "undefined" &&
  document.querySelector('meta[name="studio-hosted"]') !== null;
let csrf = "";
const authChannel = isHosted
  ? new BroadcastChannel("unified-db-studio-auth")
  : undefined;
if (authChannel)
  authChannel.onmessage = () =>
    window.dispatchEvent(new Event("studio-session-ended"));
export function setCsrf(value: string) {
  csrf = value;
}
// Local launch token. localStorage is scoped to scheme+host+port, unlike
// cookies on 127.0.0.1, so other local servers never receive it.
const tokenKey = "unified-studio.launch-token";
let launchToken = "";
try {
  launchToken = localStorage.getItem(tokenKey) ?? "";
} catch {
  /* Storage blocked: the token lasts for this page only. */
}
export function setLaunchToken(token: string) {
  launchToken = token;
  try {
    if (token) localStorage.setItem(tokenKey, token);
    else localStorage.removeItem(tokenKey);
  } catch {
    /* Storage blocked: the token lasts for this page only. */
  }
}
export function getLaunchToken(): string {
  return launchToken;
}
export async function studioFetch(input: string, init: RequestInit = {}) {
  const requestCsrf = csrf;
  const headers = new Headers(init.headers);
  if (!isHosted && launchToken && !headers.has("Authorization"))
    headers.set("Authorization", `Bearer ${launchToken}`);
  if (isHosted) {
    headers.delete("Authorization");
    if (init.method && init.method !== "GET")
      headers.set("X-Studio-CSRF", csrf);
  }
  const response = await fetch(input, {
    ...init,
    headers,
    credentials: "same-origin",
  });
  if (!isHosted && response.status === 403 && input !== "/api/unlock")
    window.dispatchEvent(new Event("studio-locked"));
  if (isHosted && requestCsrf !== csrf)
    throw Error(
      "Studio session changed. Reconcile pending request IDs before retrying.",
    );
  if (isHosted && !input.startsWith("/api/auth/")) {
    const result = await response
      .clone()
      .json()
      .catch(() => ({}));
    if (/Authentication required|temporary password/.test(result.error ?? ""))
      window.dispatchEvent(new Event("studio-session-ended"));
  }
  return response;
}
export async function authRequest(path: string, body?: unknown) {
  const response = await studioFetch(
    path,
    body === undefined
      ? {}
      : {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(body),
        },
  );
  const result = await response.json();
  if (!response.ok || !result.ok)
    throw Error(result.error || "Studio request failed");
  if (
    ["/api/auth/login", "/api/auth/logout", "/api/auth/password"].includes(path)
  )
    authChannel?.postMessage("changed");
  return result;
}
