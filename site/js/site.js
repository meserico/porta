// Language and theme choices, the live encryption sample and the links to the latest release.
const store = (key, value) => { try { localStorage.setItem(key, value); } catch { /* private mode */ } };

document.querySelectorAll(".lang a").forEach((a) => a.addEventListener("click", () => store("porta-lang", a.lang)));
const menu = document.querySelector(".lang");
document.addEventListener("click", (e) => { if (!menu.contains(e.target)) menu.open = false; });
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && menu.open) { menu.open = false; menu.querySelector("summary").focus(); }
});

const root = document.documentElement;
const button = document.getElementById("theme");
const system = matchMedia("(prefers-color-scheme: dark)");
const isDark = () => (root.dataset.theme ? root.dataset.theme === "dark" : system.matches);
const showTheme = () => button.setAttribute("aria-pressed", isDark());
button.addEventListener("click", () => { root.dataset.theme = isDark() ? "light" : "dark"; store("theme", root.dataset.theme); showTheme(); });
system.addEventListener("change", showTheme);
showTheme();

// What the visitor types is encrypted here, in the page, and goes nowhere.
const plain = document.getElementById("plain");
const cipher = document.getElementById("cipher");
if (window.crypto?.subtle) {
  const key = crypto.subtle.generateKey({ name: "AES-GCM", length: 256 }, false, ["encrypt"]);
  let turn = 0;
  const encrypt = async () => {
    const mine = ++turn;
    const iv = crypto.getRandomValues(new Uint8Array(12));
    const data = await crypto.subtle.encrypt({ name: "AES-GCM", iv }, await key, new TextEncoder().encode(plain.value));
    if (mine === turn) cipher.textContent = [...new Uint8Array(data)].map((b) => b.toString(16).padStart(2, "0")).join(" ");
  };
  plain.addEventListener("input", encrypt);
  encrypt();
} else plain.readOnly = true;

// Until the release is known (or without GitHub's API) every link leads to the releases page.
const agent = navigator.userAgent;
const os = /Android|iPhone|iPad/.test(agent) ? null : /Windows/.test(agent) ? "windows" : /Macintosh/.test(agent) ? "mac" : /Linux|X11/.test(agent) ? "linux" : null;
const names = { windows: "Windows", mac: "macOS", linux: "Linux" };
const get = document.getElementById("get");
const mine = os && document.querySelector(`[data-os="${os}"]`);
if (mine) { mine.classList.add("mine"); get.textContent = get.dataset.for.replace("{os}", names[os]); }

const release = document.getElementById("release");
fetch("https://api.github.com/repos/meserico/porta/releases/latest").then(async (r) => {
  if (r.status === 404) { release.textContent = release.dataset.soon; return; }
  if (!r.ok) return;
  const { tag_name, published_at, assets } = await r.json();
  const date = new Date(published_at).toLocaleDateString(root.lang, { year: "numeric", month: "long", day: "numeric" });
  release.textContent = release.dataset.released.replace("{version}", tag_name.replace(/^v/, "")).replace("{date}", date);
  for (const a of document.querySelectorAll("[data-asset]")) {
    const asset = assets.find((x) => x.name.endsWith(a.dataset.asset));
    if (!asset) continue;
    a.href = asset.browser_download_url;
    a.querySelector("small").textContent = `${(asset.size / 1048576).toLocaleString(root.lang, { maximumFractionDigits: 0 })} MB`;
  }
  // Browsers hide the processor: only Windows has a single package that is surely the right one.
  get.href = os === "windows" ? mine.querySelector("a").href : "#download";
}).catch(() => {});
