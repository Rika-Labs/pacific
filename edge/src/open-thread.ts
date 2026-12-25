/**
 * `/open/chat/{id}?workspace={locator}`: the address a commit carries for the conversation it was
 * made in. GitHub links only `https`, so this page hands the conversation to the app. It says
 * nothing about it: who may read it is the app's to check.
 */
const THREAD_RE = /^[A-Za-z0-9_-]{1,128}$/;
const WORKSPACE_RE = /^[0-9a-f]{16}$/;

const page = (link: string): string => `<!doctype html>
<html lang="en">
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex">
<meta http-equiv="refresh" content="0;url=${link}">
<title>Open in Pacific</title>
<style>
  body { margin: 0; min-height: 100vh; display: grid; place-content: center; justify-items: center; gap: 20px;
    background: #225f8a; color: #fff; font: 17px/1.5 -apple-system, system-ui, sans-serif; text-align: center }
  h1 { margin: 0; font-size: 28px; font-weight: 600 }
  p { margin: 0; max-width: 32ch }
  a { padding: 12px 24px; border-radius: 999px; background: #fff; color: #174766; font-weight: 600; text-decoration: none }
  a:focus-visible { outline: 3px solid #fff; outline-offset: 3px }
</style>
<h1>Pacific</h1>
<p>This thread opens in the Pacific app, for the person who made it.</p>
<a href="${link}">Open in Pacific</a>
</html>
`;

export const openThreadRoute = (request: Request, url: URL): Response | undefined => {
  const found = /^\/open\/chat\/([^/]+)$/.exec(url.pathname);
  if (!found || (request.method !== "GET" && request.method !== "HEAD")) return undefined;
  const thread = found[1]!;
  const workspace = url.searchParams.get("workspace") ?? "";
  if (!THREAD_RE.test(thread) || !WORKSPACE_RE.test(workspace)) return new Response("Not found", { status: 404 });
  return new Response(request.method === "HEAD" ? null : page(`pacific://open/chat/${thread}?workspace=${workspace}`), {
    headers: {
      "content-type": "text/html; charset=utf-8",
      "content-security-policy": "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; frame-ancestors 'none'",
      "referrer-policy": "no-referrer",
      "x-content-type-options": "nosniff"
    }
  });
};
