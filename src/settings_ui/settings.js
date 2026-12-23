const $ = (s) => document.querySelector(s);
const all = (s) => document.querySelectorAll(s);
const send = (cmd, value) => window.ipc.postMessage(JSON.stringify({ cmd, value }));
const LANGS = {
  auto: "Automatisch", de: "Deutsch", en: "Englisch", fr: "Französisch", es: "Spanisch", it: "Italienisch",
  pt: "Portugiesisch", nl: "Niederländisch", pl: "Polnisch", tr: "Türkisch", ru: "Russisch", uk: "Ukrainisch",
  ar: "Arabisch", zh: "Chinesisch", ja: "Japanisch", ko: "Koreanisch",
};
let s = {};
let labels = [];
let systemDark = false;
let updateReady = false;

for (const [code, name] of Object.entries(LANGS)) $("#language").add(new Option(name, code));

const save = () => send("save", s);
const segment = (attr, value) =>
  all(`[data-${attr}]`).forEach((b) => {
    const on = b.dataset[attr] === value;
    b.classList.toggle("active", on);
    b.setAttribute("aria-selected", on);
  });

function applyTheme() {
  const dark = s.theme === "dark" || (s.theme === "system" && systemDark);
  document.documentElement.dataset.theme = dark ? "dark" : "light";
}

function render() {
  segment("engine", s.engine);
  segment("mode", s.mode);
  segment("theme", s.theme || "light");
  segment("position", s.position || "bottom");
  applyTheme();
  $("#card-groq").hidden = s.engine !== "groq";
  $("#card-local").hidden = s.engine !== "local";
  $("#groq-model").value = s.groq_model;
  $("#language").value = s.language;
  $("#anim-style").value = s.preset;
  $("#mic").value = s.microphone;
  $("#mute-output").checked = s.mute_output !== false;
  $("#auto-mute-mic").checked = !!s.auto_mute_mic;
  $("#auto-update").checked = s.auto_update !== false;
}

function keycaps(list, listening) {
  $("#hotkey").replaceChildren(
    ...list.map((t) => {
      const k = document.createElement("kbd");
      k.className = listening ? "kbd listening" : "kbd";
      k.textContent = t;
      return k;
    }),
  );
  $("#change-hotkey").disabled = !!listening;
}

function status(text, kind = "") {
  $("#status").textContent = text;
  $("#status").className = `status-connected ${kind}`;
}

function renderKeys(list) {
  const box = $("#key-list");
  const note = $("#key-note");
  box.hidden = !list.length;
  note.hidden = list.length < 1;
  $("#api-key").placeholder = list.length ? "Weiteren Key (gsk_…)" : "gsk_… einfügen";
  box.replaceChildren(
    ...list.map((masked, i) => {
      const chip = document.createElement("span");
      chip.className = "key-chip";
      const idx = document.createElement("span");
      idx.className = "idx";
      idx.textContent = `#${i + 1}`;
      const code = document.createElement("span");
      code.textContent = masked;
      const del = document.createElement("button");
      del.type = "button";
      del.className = "key-del";
      del.title = "Schlüssel entfernen";
      del.textContent = "×";
      del.onclick = () => send("remove_key", i);
      chip.append(idx, code, del);
      return chip;
    }),
  );
}

function saveKey() {
  const v = $("#api-key").value.trim();
  if (!v) return;
  $("#api-key").value = "";
  status("Wird geprüft …", "busy");
  send("key", v);
}

all("[data-engine]").forEach((b) => (b.onclick = () => { s.engine = b.dataset.engine; render(); save(); }));
all("[data-mode]").forEach((b) => (b.onclick = () => { s.mode = b.dataset.mode; render(); save(); }));
all("[data-theme]").forEach((b) => (b.onclick = () => { s.theme = b.dataset.theme; render(); save(); }));
all("[data-position]").forEach((b) => (b.onclick = () => { s.position = b.dataset.position; render(); save(); }));
for (const [id, field] of [["groq-model", "groq_model"], ["language", "language"], ["anim-style", "preset"], ["mic", "microphone"]])
  $(`#${id}`).onchange = (e) => { s[field] = e.target.value; save(); };
for (const [id, field] of [["mute-output", "mute_output"], ["auto-mute-mic", "auto_mute_mic"], ["auto-update", "auto_update"]])
  $(`#${id}`).onchange = (e) => { s[field] = e.target.checked; save(); };
$("#check-update").onclick = () => {
  const st = $("#update-status");
  if (updateReady) {
    st.textContent = "Wird geladen …";
    st.className = "status-connected busy";
    send("install_update");
  } else {
    st.textContent = "Suche …";
    st.className = "status-connected busy";
    send("check_update");
  }
};
$("#save-key").onclick = saveKey;
$("#api-key").addEventListener("keydown", (e) => {
  if (e.key === "Enter") {
    saveKey();
  } else if ((e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === "v") {
    e.preventDefault();
    send("paste");
  }
});
$("#test").onclick = () => { status("Wird geprüft …", "busy"); send("test"); };
$("#pick-model").onclick = () => send("pick_model");
$("#preview").onclick = () => send("preview", s.preset);
$("#change-hotkey").onclick = () => { keycaps(["Tasten drücken …"], true); send("capture"); };
$("#autostart").onchange = (e) => send("autostart", e.target.checked);
document.oncontextmenu = (e) => e.target.tagName !== "INPUT" && e.preventDefault();
document.addEventListener("keydown", (e) => {
  const k = e.key.toLowerCase();
  if (e.key === "F5" || e.key === "F12" || ((e.ctrlKey || e.metaKey) && ["r", "p", "f", "s", "u", "g"].includes(k))) {
    e.preventDefault();
  }
});

window.receive = (m) => {
  if (m.kind === "init") {
    s = m.settings;
    labels = m.hotkey;
    systemDark = !!m.system_dark;
    $("#mic").add(new Option("Systemstandard", ""));
    for (const [id, name] of m.microphones) $("#mic").add(new Option(name, id));
    // A saved but unplugged microphone stays selected; recording falls back to the default.
    if (s.microphone && !m.microphones.some(([id]) => id === s.microphone))
      $("#mic").add(new Option("Nicht verbunden", s.microphone));
    if (!LANGS[s.language]) $("#language").add(new Option(s.language, s.language));
    $("#autostart").checked = m.autostart;
    $("#local-model").value = m.model;
    if (m.version) $("#version-label").textContent = `Version v${m.version}`;
    renderKeys(m.keys || []);
    keycaps(labels);
    render();
  } else if (m.kind === "update") {
    updateReady = !!m.available;
    const st = $("#update-status");
    st.textContent = m.text || "";
    st.className = `status-connected ${m.error ? "error" : ""}`;
    $("#check-update").textContent = updateReady ? `Auf v${m.version} aktualisieren` : "Updates prüfen";
  } else if (m.kind === "status") {
    status(m.text, m.ok ? "" : "error");
    renderKeys(m.keys || []);
  } else if (m.kind === "paste") {
    const el = $("#api-key");
    const t = (m.text || "").replace(/[\r\n]+/g, "").trim();
    if (t) {
      const start = el.selectionStart ?? el.value.length;
      const end = el.selectionEnd ?? el.value.length;
      el.value = el.value.slice(0, start) + t + el.value.slice(end);
      el.setSelectionRange(start + t.length, start + t.length);
      el.focus();
    }
  } else if (m.kind === "keys") {
    renderKeys(m.keys || []);
    status("", "");
  } else if (m.kind === "model") {
    s.local_model = m.path;
    $("#local-model").value = m.name;
    save();
  } else if (m.kind === "hotkey") {
    if (m.hotkey) { s.hotkey = m.hotkey; labels = m.labels; save(); }
    keycaps(labels);
  }
};
send("ready");
