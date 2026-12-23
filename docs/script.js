// Links the download buttons straight to the files of the latest GitHub release
// and highlights the visitor's platform. Without the API (offline, rate limit,
// private repo) every button keeps pointing at the releases page.
(() => {
  const REPO = "balthier82/porta";

  const platform = (() => {
    const ua = navigator.userAgent;
    if (/Windows/i.test(ua)) return "windows";
    if (/Mac OS X|Macintosh/i.test(ua) && !/iPhone|iPad/i.test(ua)) return "mac";
    if (/Linux|X11/i.test(ua) && !/Android/i.test(ua)) return "linux";
    return null;
  })();

  const cards = [...document.querySelectorAll(".dl")];
  // On macOS, Apple Silicon is the default suggestion (Intel stays one click away).
  const preferred = cards.find((c) => c.dataset.os === platform);
  if (preferred) preferred.classList.add("recommended");

  const primary = document.getElementById("primary-download");
  const primaryLabel = document.getElementById("primary-label");
  const names = { windows: "Windows", mac: "macOS", linux: "Linux" };
  if (platform) primaryLabel.textContent = `Download for ${names[platform]}`;

  const mb = (bytes) => `${(bytes / 1048576).toFixed(1)} MB`;

  fetch(`https://api.github.com/repos/${REPO}/releases/latest`, { headers: { Accept: "application/vnd.github+json" } })
    .then((r) => (r.ok ? r.json() : Promise.reject(r.status)))
    .then((release) => {
      const version = release.tag_name;
      document.getElementById("version-label").textContent = `Version ${version.replace(/^v/, "")}`;
      if (release.published_at) {
        const date = new Date(release.published_at).toLocaleDateString(undefined, { year: "numeric", month: "long", day: "numeric" });
        document.getElementById("release-date").textContent = `${version} was released on ${date}.`;
      }
      for (const card of cards) {
        const asset = release.assets.find((a) => a.name.endsWith(card.dataset.asset));
        if (!asset) continue;
        card.href = asset.browser_download_url;
        card.querySelector(".size").textContent = mb(asset.size);
        if (card === preferred) primary.href = asset.browser_download_url;
      }
    })
    .catch(() => { /* keep the releases-page links */ });
})();
