"use strict";

const $ = (id) => document.getElementById(id);
const TOKEN_KEY = "coral.mobile.token";
const state = {
  token: "",
  authRequired: false,
  tab: "home",
  containers: [],
  images: [],
  activeLogId: null,
};

function showToast(msg) {
  const el = $("toast");
  if (!el) return;
  el.textContent = msg;
  el.hidden = false;
  clearTimeout(showToast._t);
  showToast._t = setTimeout(() => { el.hidden = true; }, 2800);
}

function fmtBytes(n) {
  const v = Number(n) || 0;
  if (v < 1024) return `${v} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let u = -1;
  let num = v;
  while (num >= 1024 && u < units.length - 1) { num /= 1024; u += 1; }
  return `${num.toFixed(1)} ${units[u]}`;
}

function absorbQrTokenFromHash() {
  const h = window.location.hash || "";
  if (h.startsWith("#token=")) {
    const raw = decodeURIComponent(h.slice("#token=".length)).trim();
    if (raw) {
      sessionStorage.setItem(TOKEN_KEY, raw);
      state.token = raw;
    }
    history.replaceState(null, "", window.location.pathname + window.location.search);
  } else {
    state.token = sessionStorage.getItem(TOKEN_KEY) || "";
  }
}

function setConnPill(text, tone) {
  const p = $("conn-pill");
  p.textContent = text;
  p.className = "pill" + (tone ? ` ${tone}` : "");
}

function showAuthGate(errMsg) {
  $("auth-gate").hidden = false;
  $("app-main").hidden = true;
  $("bottom-nav").hidden = true;
  const errEl = $("auth-error");
  errEl.textContent = errMsg || "";
  errEl.hidden = !errMsg;
  setConnPill("Locked", "warn");
}

function showAppShell() {
  $("auth-gate").hidden = true;
  $("app-main").hidden = false;
  $("bottom-nav").hidden = false;
  $("signout-btn").hidden = !state.authRequired;
}

async function api(path, opts = {}) {
  const headers = { Accept: "application/json", ...(opts.headers || {}) };
  if (state.token) headers.Authorization = `Bearer ${state.token}`;
  if (opts.body && !headers["Content-Type"]) headers["Content-Type"] = "application/json";
  const res = await fetch(path, { ...opts, headers, credentials: "same-origin" });
  if (res.status === 401) {
    showAuthGate("Invalid or missing Bearer token.");
    throw new Error("Unauthorized");
  }
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data.error || `HTTP ${res.status}`);
  return data;
}

function makePill(text, tone) {
  const s = document.createElement("span");
  s.className = `pill ${tone || ""}`;
  s.textContent = text;
  return s;
}

function makeButton(label, cls, onClick) {
  const b = document.createElement("button");
  b.type = "button";
  b.className = `btn sm ${cls || ""}`.trim();
  b.textContent = label;
  b.addEventListener("click", onClick);
  return b;
}

function wireDialogLightDismiss(dlg, onRefresh) {
  if (!("closedBy" in HTMLDialogElement.prototype)) {
    dlg.addEventListener("click", (ev) => {
      if (ev.target !== dlg) return;
      const r = dlg.getBoundingClientRect();
      const inside = r.top <= ev.clientY && ev.clientY <= r.top + r.height
        && r.left <= ev.clientX && ev.clientX <= r.left + r.width;
      if (!inside) dlg.close();
    });
  }
  $("log-close-btn").addEventListener("click", () => dlg.close());
  $("log-done-btn").addEventListener("click", () => dlg.close());
  $("log-refresh-btn").addEventListener("click", onRefresh);
}
