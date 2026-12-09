// The launch token. localStorage is scoped to scheme, host and port, unlike cookies on
// 127.0.0.1, so other local servers never receive it.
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
  const headers = new Headers(init.headers);
  if (launchToken && !headers.has("Authorization"))
    headers.set("Authorization", `Bearer ${launchToken}`);
  const response = await fetch(input, {
    ...init,
    headers,
    credentials: "same-origin",
  });
  if (response.status === 403 && input !== "/api/unlock")
    window.dispatchEvent(new Event("studio-locked"));
  return response;
}
