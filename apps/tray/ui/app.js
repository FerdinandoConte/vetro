// The window only draws the view the Rust side sends and forwards clicks (src/core.rs).
// Text goes in with textContent; the QR is an <img> with a data: URL, never inline SVG.
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);

let view = null;
let tab = "status";
let confirming = null; // fingerprint whose "Unpair" is waiting for its confirmation

function showTab(name) {
  // Leaving the Pair tab hides the QR, so the token must die with it.
  if (tab === "pair" && name !== "pair" && view && (view.qr_svg || view.qr_starting)) invoke("pair_stop");
  tab = name;
  for (const b of document.querySelectorAll("#tabs button")) {
    b.setAttribute("aria-selected", String(b.dataset.tab === name));
  }
  for (const s of document.querySelectorAll("main section")) s.hidden = s.id !== name;
}

function button(text, cls, onclick) {
  const b = document.createElement("button");
  b.textContent = text;
  if (cls) b.className = cls;
  b.addEventListener("click", onclick);
  return b;
}

function renderDevices(v) {
  const list = $("device-list");
  list.replaceChildren();
  if (!v.devices.some((d) => d.fingerprint === confirming)) confirming = null;
  $("no-devices").hidden = v.devices.length > 0;
  for (const d of v.devices) {
    const li = document.createElement("li");
    const name = document.createElement("span");
    name.className = "name";
    name.textContent = d.label;
    name.title = d.fingerprint;
    li.append(name);
    if (d.connected) {
      const badge = document.createElement("span");
      badge.className = "badge";
      badge.textContent = "Connected";
      li.append(badge);
    }
    if (confirming === d.fingerprint) {
      li.append(
        button("Confirm unpair", "danger", () => {
          confirming = null;
          invoke("unpair", { fingerprint: d.fingerprint });
        }),
        button("Cancel", "", () => {
          confirming = null;
          renderDevices(view);
        }),
      );
    } else {
      li.append(button("Unpair", "", () => {
        confirming = d.fingerprint;
        renderDevices(view);
      }));
    }
    list.append(li);
  }
}

function render(v) {
  view = v;
  $("headline").textContent = v.headline;
  $("dot").className = "dot " + v.mode;
  $("note").textContent = v.note || "";
  $("summary").textContent = v.can_pair
    ? `${v.devices.length} paired tablet${v.devices.length === 1 ? "" : "s"}.`
    : "";
  $("error").hidden = !v.error;
  $("error").textContent = v.error || "";

  $("qr-box").hidden = !v.qr_svg;
  if (v.qr_svg) $("qr").src = "data:image/svg+xml;charset=utf-8," + encodeURIComponent(v.qr_svg);
  else $("qr").removeAttribute("src");
  $("qr-wait").hidden = !v.qr_starting;
  $("pair-start").hidden = !!v.qr_svg;
  $("pair-start").disabled = !v.can_pair || v.qr_starting;
  $("pair-hide").hidden = !v.qr_svg;

  renderDevices(v);

  $("bind").value = v.bind || "";
  if (document.activeElement !== $("bitrate") && v.bitrate_kbps != null) $("bitrate").value = v.bitrate_kbps;
  $("bitrate").min = v.bitrate_min;
  $("bitrate").max = v.bitrate_max;
  $("bitrate").disabled = $("bitrate-save").disabled = !v.can_pair;
  $("bitrate-hint").textContent =
    `${v.bitrate_min}-${v.bitrate_max} kbit/s. The engine never exceeds it; it applies from the next stream and is forgotten when the engine restarts.`;
}

for (const b of document.querySelectorAll("#tabs button")) {
  b.addEventListener("click", () => showTab(b.dataset.tab));
}
$("pair-start").addEventListener("click", () => invoke("pair_start"));
$("pair-hide").addEventListener("click", () => invoke("pair_stop"));
$("bitrate-save").addEventListener("click", () => invoke("set_bitrate", { kbps: Math.trunc(Number($("bitrate").value)) }));

listen("view", (e) => render(e.payload));
invoke("get_view").then(render);
