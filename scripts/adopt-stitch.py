"""Turns the Stitch export into the embedded settings page. Usage: adopt-stitch.py <stitch.html>"""
import re, sys, pathlib
h = pathlib.Path(sys.argv[1]).read_text(encoding="utf-8")

def sub(old, new, count=1):
    global h
    assert h.count(old) >= 1, old
    h = h.replace(old, new, count)

h = re.sub(r'<link [^>]*fonts\.[^>]*>\n?', '', h)
chevron = ("url(\"data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' width='10' height='6' fill='none' "
           "stroke='%237A7F8C' stroke-width='1.6' stroke-linecap='round' stroke-linejoin='round'%3E%3Cpath d='M1 1l4 4 4-4'/%3E%3C/svg%3E\")")
h = re.sub(r'url\(https://www\.gstatic[^)]*\)', lambda _: chevron, h)
sub("<style>", "<style>@font-face { font-family: Inter; font-weight: 400 600; src: url(data:font/woff2;base64,{{INTER}}) format(\"woff2\") }\n")
sub("</style>", """
[hidden] { display: none !important }
body { user-select: none; cursor: default }
::-webkit-scrollbar { display: none }
#mic { max-width: 300px; text-overflow: ellipsis }
.status-connected.error { color: #D23B2C }
.status-connected.busy { color: var(--text-secondary) }
.kbd.listening { color: var(--accent); border-color: var(--accent) }
.seg-btn:focus-visible { outline: 2px solid rgba(255, 106, 61, 0.5) }
.btn:active { background: #F1F1F4 }</style>""")
sub('role="tab" type="button">Groq API', 'data-engine="groq" role="tab" type="button">Groq API')
sub('role="tab" type="button">Lokal', 'data-engine="local" role="tab" type="button">Lokal')
sub('<!-- Groq API Card -->\n<div class="card">', '<div class="card" id="card-groq">')
sub('<!-- Lokal Card Variant -->\n<div class="card">', '<div class="card" id="card-local" hidden>')
sub('type="button">Speichern', 'id="save-key" type="button">Speichern')
sub('type="button">Verbindung testen', 'id="test" type="button">Verbindung testen')
sub('<span class="status-connected">Verbunden</span>', '<span class="status-connected" id="status" role="status"></span>')
sub(' value="ggml-large-v3-turbo-q5_0.bin"', ' placeholder="Kein Modell gewählt"')
sub('type="button">Auswählen', 'id="pick-model" type="button">Auswählen')
sub('<option>Dezent</option>\n<option>Minimal</option>', '<option value="FluidRise">Fluid Rise</option>\n<option value="LiquidExpansion">Liquid Expansion</option>')
sub('<option selected="">Dynamic', '<option value="DynamicIsland">Dynamic')
sub('type="button">Vorschau testen', 'id="preview" type="button">Vorschau testen')
h = re.sub(r'<span aria-label="Strg Win" class="keycaps">.*?</span>', '<span class="keycaps" id="hotkey"></span>', h, flags=re.S)
sub('type="button">Ändern', 'id="change-hotkey" type="button">Ändern')
sub('role="tab" type="button">Halten', 'data-mode="hold" role="tab" type="button">Halten')
sub('role="tab" type="button">Umschalten', 'data-mode="toggle" role="tab" type="button">Umschalten')
h = re.sub(r'(<select class="select" id="(?:language|mic)">).*?(</select>)', r'\1\2', h, flags=re.S)
sub('<input checked="" id="autostart"', '<input id="autostart"')
sub("</body>", "<script>{{SCRIPT}}</script>\n</body>")
h = re.sub(r'<!-- .*? -->\n', '', h)
out = pathlib.Path(__file__).parent.parent / "src/settings_ui/settings.html"
out.write_text(h, encoding="utf-8")
