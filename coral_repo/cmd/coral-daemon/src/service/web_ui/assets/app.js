"use strict";

function switchTab(tab) {
  state.tab = tab;
  ["home", "containers", "security", "images"].forEach((k) => {
    $(`tab-${k}`).hidden = k !== tab;
  });
  document.querySelectorAll(".nav-btn").forEach((btn) => {
    const active = btn.dataset.tab === tab;
    btn.classList.toggle("active", active);
    if (active) btn.setAttribute("aria-current", "page");
    else btn.removeAttribute("aria-current");
  });
}

function renderContainerCard(c) {
  const card = document.createElement("article");
  card.className = "item";

  const top = document.createElement("div");
  top.className = "item-top";
  const left = document.createElement("div");
  const title = document.createElement("div");
  title.className = "item-title";
  title.textContent = c.name || c.id;
  const meta = document.createElement("div");
  meta.className = "item-meta";
  const parts = [c.image || "unknown"];
  if (c.ip) parts.push(c.ip);
  if (c.ports) parts.push(c.ports);
  meta.textContent = parts.join(" • ");
  left.append(title, meta);

  const tone = c.state === "running" ? (c.paused ? "warn" : "ok") : "";
  top.append(left, makePill(c.paused ? "paused" : c.state, tone));

  const row = document.createElement("div");
  row.className = "btn-row";
  if (c.state === "running") {
    row.append(
      makeButton("Stop", "", () => containerAction(c.id, "stop")),
      makeButton("Restart", "", () => containerAction(c.id, "restart")),
      makeButton(c.paused ? "Resume" : "Pause", "", () =>
        containerAction(c.id, c.paused ? "unpause" : "pause")),
    );
  } else {
    row.append(
      makeButton("Start", "primary", () => containerAction(c.id, "start")),
      makeButton("Remove", "danger", () => containerAction(c.id, "delete")),
    );
  }
  row.append(makeButton("Logs", "", () => openLogs(c)));

  card.append(top, row);
  return card;
}

function renderContainers() {
  const q = ($("ctr-search").value || "").trim().toLowerCase();
  const filtered = state.containers.filter(
    (c) => !q || (c.name || "").toLowerCase().includes(q) || (c.image || "").toLowerCase().includes(q),
  );
  const fullList = $("ctr-list");
  fullList.replaceChildren();
  if (!filtered.length) {
    const p = document.createElement("p");
    p.className = "muted small";
    p.textContent = "No matching containers.";
    fullList.append(p);
  } else {
    filtered.forEach((c) => fullList.append(renderContainerCard(c)));
  }

  const homeList = $("home-containers");
  homeList.replaceChildren();
  const active = state.containers.filter((c) => c.state === "running").slice(0, 4);
  if (!active.length) {
    const p = document.createElement("p");
    p.className = "muted small";
    p.textContent = "No running containers right now.";
    homeList.append(p);
  } else {
    active.forEach((c) => homeList.append(renderContainerCard(c)));
  }
}

function renderImages() {
  const list = $("img-list");
  list.replaceChildren();
  if (!state.images.length) {
    const p = document.createElement("p");
    p.className = "muted small";
    p.textContent = "No local images installed.";
    list.append(p);
    return;
  }
  state.images.forEach((img) => {
    const row = document.createElement("div");
    row.className = "item";
    const top = document.createElement("div");
    top.className = "item-top";
    const title = document.createElement("div");
    title.className = "item-title";
    title.textContent = (img.repoTags && img.repoTags[0]) || img.id;
    top.append(title, makePill(fmtBytes(img.size), ""));
    row.append(top);
    list.append(row);
  });
}

function renderAudit(report) {
  const list = $("audit-list");
  list.replaceChildren();
  $("kpi-cis").textContent = `${report.score}/100`;
  $("kpi-sec-sub").textContent = `${report.passed} pass · ${report.warned} warn · ${report.failed} fail`;
  (report.checks || []).forEach((chk) => {
    const el = document.createElement("div");
    el.className = "item";
    const top = document.createElement("div");
    top.className = "item-top";
    const title = document.createElement("div");
    title.className = "item-title";
    title.textContent = `${chk.id} — ${chk.title}`;
    const tone = chk.status === "pass" ? "ok" : chk.status === "warn" ? "warn" : "bad";
    top.append(title, makePill(chk.status.toUpperCase(), tone));
    const detail = document.createElement("div");
    detail.className = "item-meta";
    detail.textContent = chk.detail;
    el.append(top, detail);
    if (chk.remediation) {
      const fix = document.createElement("div");
      fix.className = "item-meta";
      fix.textContent = `Fix: ${chk.remediation}`;
      el.append(fix);
    }
    list.append(el);
  });
}

async function containerAction(id, act) {
  try {
    if (act === "delete") {
      await api(`/api/containers/${encodeURIComponent(id)}`, { method: "DELETE" });
    } else {
      await api(`/api/containers/${encodeURIComponent(id)}/${act}`, { method: "POST" });
    }
    showToast(`Container ${act} OK`);
    await refreshAll();
  } catch (e) {
    showToast(e.message || `Action ${act} failed`);
  }
}

async function openLogs(c) {
  state.activeLogId = c.id;
  $("log-title").textContent = c.name || c.id;
  $("log-meta").textContent = `${c.image} • ${c.state}`;
  $("log-body").textContent = "Loading logs…";
  const dlg = $("log-dialog");
  if (!dlg.open) dlg.showModal();
  await fetchActiveLogs();
}

async function fetchActiveLogs() {
  if (!state.activeLogId) return;
  try {
    const res = await api(`/api/containers/${encodeURIComponent(state.activeLogId)}/logs`);
    $("log-body").textContent = res.log || "(no log output yet)";
  } catch (e) {
    $("log-body").textContent = `Error: ${e.message}`;
  }
}

async function refreshAll() {
  try {
    const ov = await api("/api/overview");
    showAppShell();
    setConnPill("Online", "ok");
    $("host-sub").textContent = `Coral v${ov.version} • ${ov.rootless ? "Rootless" : "Rootful"}`;
    $("kpi-running").textContent = String(ov.runningContainers);
    $("kpi-total").textContent = `${ov.totalContainers} total`;
    $("kpi-images").textContent = String(ov.imagesCount);
    $("kpi-disk").textContent = fmtBytes(ov.imagesBytes);
    $("kpi-pods").textContent = String(ov.podsCount);
    $("kpi-rootless").textContent = ov.landlockAbi ? `Landlock v${ov.landlockAbi}` : "OCI";
    state.containers = ov.containers || [];
    state.images = ov.images || [];
    renderContainers();
    renderImages();
    if (ov.audit) renderAudit(ov.audit);
  } catch (e) {
    if (e.message !== "Unauthorized") {
      setConnPill("Error", "bad");
      showToast(e.message || "Failed to refresh");
    }
  }
}

async function runAudit() {
  const btn = $("run-audit-btn");
  btn.disabled = true;
  try {
    const rep = await api("/api/security/audit", { method: "POST" });
    renderAudit(rep);
    showToast(`CIS Audit: ${rep.score}/100`);
  } catch (e) {
    showToast(e.message || "Audit failed");
  } finally {
    btn.disabled = false;
  }
}

async function runScan(e) {
  e.preventDefault();
  const image = $("scan-image").value.trim();
  if (!image) return;
  const btn = $("scan-btn");
  btn.disabled = true;
  $("scan-out").textContent = `Scanning ${image} against OSV.dev…`;
  try {
    const rep = await api("/api/security/scan", {
      method: "POST",
      body: JSON.stringify({ image }),
    });
    const s = rep.summary || {};
    const lines = [
      `${rep.image} (${rep.osEcosystem}) — ${rep.packagesScanned} packages`,
      `Findings: ${s.total || 0} (CRITICAL: ${s.critical || 0}, HIGH: ${s.high || 0}, MEDIUM: ${s.medium || 0}, LOW: ${s.low || 0})`,
      "",
      ...(rep.findings || []).slice(0, 20).map((f) => `[${f.severity}] ${f.id} ${f.package}@${f.version} — ${f.summary}`),
    ];
    $("scan-out").textContent = lines.join("\n");
  } catch (err) {
    $("scan-out").textContent = `Scan failed: ${err.message}`;
  } finally {
    btn.disabled = false;
  }
}

async function init() {
  absorbQrTokenFromHash();
  wireDialogLightDismiss($("log-dialog"), fetchActiveLogs);
  if ("serviceWorker" in navigator) {
    navigator.serviceWorker.register("/sw.js").catch(() => {});
  }

  document.querySelectorAll(".nav-btn").forEach((b) =>
    b.addEventListener("click", () => switchTab(b.dataset.tab)),
  );
  document.querySelectorAll("[data-go-tab]").forEach((b) =>
    b.addEventListener("click", () => switchTab(b.dataset.goTab)),
  );
  $("ctr-search").addEventListener("input", renderContainers);
  $("refresh-btn").addEventListener("click", refreshAll);
  $("run-audit-btn").addEventListener("click", runAudit);
  $("scan-form").addEventListener("submit", runScan);
  $("signout-btn").addEventListener("click", () => {
    sessionStorage.removeItem(TOKEN_KEY);
    state.token = "";
    showAuthGate("");
  });
  $("auth-form").addEventListener("submit", async (e) => {
    e.preventDefault();
    state.token = $("auth-token-input").value.trim();
    sessionStorage.setItem(TOKEN_KEY, state.token);
    await refreshAll();
  });

  try {
    const health = await fetch("/api/health").then((r) => r.json());
    state.authRequired = Boolean(health.authRequired);
    $("host-sub").textContent = `Coral v${health.version || "2.11.0"}`;
    if (state.authRequired && !state.token) {
      showAuthGate("");
      return;
    }
    await refreshAll();
    setInterval(() => {
      if (!document.hidden && !$("app-main").hidden) refreshAll();
    }, 10000);
  } catch {
    setConnPill("Offline", "bad");
    showToast("Cannot reach Coral daemon");
  }
}

init();
