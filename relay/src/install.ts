const headers = {
  "Cache-Control": "no-store", "Referrer-Policy": "no-referrer",
  "X-Robots-Tag": "noindex, nofollow", "X-Content-Type-Options": "nosniff"
};

// The install token lives in the URL fragment. Link previews cannot redeem it,
// and neither the request URL nor referrer contains the token.
export function installPage(request: Request, status = 200): Response {
  const fr = /^fr\b/i.test(request.headers.get("Accept-Language") ?? "");
  const heading = fr ? "Remote Debugger pour Android" : "Remote Debugger for Android";
  const help = fr ? "Ce lien permet uniquement de télécharger l’application." : "This link only downloads the app.";
  const expired = fr ? "Lien expiré ou déjà utilisé. Demandez un nouveau lien." : "Link expired or already used. Ask for a new link.";
  const retry = fr ? "Téléchargement indisponible. Réessayez plus tard." : "Download unavailable. Please try again later.";
  const nonce = crypto.randomUUID();
  return new Response(`<!doctype html><html lang="${fr ? "fr" : "en"}"><head>
<meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>${heading}</title>
<style nonce="${nonce}">
body { margin:0; background:#101318; color:#f8f9fc; text-align:center; font:16px/1.45 system-ui,sans-serif }
main { max-width:440px; padding:14vh 20px 36px; margin:auto }
svg { width:48px; color:#7ebfff }
h1 { margin:12px 0; font-size:clamp(20px,5vw,25px) }
p { color:#c6cbd3; margin:0 0 32px }
button { width:100%; min-height:52px; border:0; background:#7ebfff; color:#0a1018; border-radius:11px; font:inherit; font-weight:650 }
</style></head><body><main>
<svg aria-hidden="true" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M12 2v13m-5-5 5 5 5-5M2 16v4q0 2 2 2h16q2 0 2-2v-4"/></svg>
<h1>${heading}</h1><p id="help">${status === 503 ? retry : status === 200 ? help : expired}</p>
${status === 200 ? `<form action="/install" method="post" hidden>
<input type="hidden" name="token"><button>${fr ? "Télécharger l’APK" : "Download APK"}</button></form>
<script nonce="${nonce}">
const token = location.hash.slice(1);
if (/^[0-9A-F]{64}$/.test(token)) {
  document.querySelector("input").value = token;
  document.querySelector("form").hidden = false;
} else document.getElementById("help").textContent = "${expired}";
</script>` : ""}
</main></body></html>`, { status, headers: {
    ...headers, "Content-Type": "text/html;charset=utf-8",
    "Content-Security-Policy": `default-src 'none'; script-src 'nonce-${nonce}'; style-src 'nonce-${nonce}'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'`
  } });
}

export async function receiverApk(request: Request, assets: Fetcher): Promise<Response> {
  const file = await assets.fetch(new Request(new URL("/receiver.apk", request.url), { redirect: "manual" }));
  if (file.status !== 200) return installPage(request, 503);
  return new Response(file.body, { headers: {
    ...headers, "Content-Type": "application/vnd.android.package-archive",
    "Content-Disposition": 'attachment; filename="RemoteDebugger.apk"'
  } });
}
