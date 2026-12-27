"""An order form that re-renders its section on every choice (all refs change) and has a sticky
cookie bar over the submit button. Agents chained `click @e43 && click @e32` → ✗ Unknown ref, and
hit 'is covered by <div.sticky…>'."""


def handle(req, site):
    if req.path == "/order" and req.method == "GET":
        script = r"""
const s = { mode: '', slot: '' };
const sec = document.getElementById('sec');
function render() {
  let h = '<fieldset><legend>Hoe wil je je box ontvangen?</legend>' +
    ['Bezorgen', 'Afhalen'].map(m => `<label><input type="radio" name="mode" value="${m}" ${s.mode === m ? 'checked' : ''}> ${m}</label>`).join(' ') + '</fieldset>';
  if (s.mode === 'Bezorgen') {
    h += '<fieldset><legend>Bezorgmoment</legend>' + ['Vrijdagavond 18-21', 'Zaterdagochtend 8-12', 'Zaterdagmiddag 13-17'].map(t =>
      `<label><input type="radio" name="slot" value="${t}" ${s.slot === t ? 'checked' : ''}> ${t}</label>`).join('<br>') + '</fieldset>';
    if (s.slot) h += '<label>Opmerking voor de bezorger <input id="note" name="note"></label>';
  }
  if (s.mode === 'Afhalen') h += '<p>Afhalen bij de winkel, Oudegracht 12.</p>';
  sec.innerHTML = h;
  sec.querySelectorAll('input[type=radio]').forEach(r => r.onchange = () => { const note = document.getElementById('note')?.value || ''; s[r.name] = r.value; render(); if (document.getElementById('note')) document.getElementById('note').value = note; });
}
render();
document.getElementById('f').onsubmit = e => { e.preventDefault();
  bxPost('/order', { box: document.querySelector('select').value, mode: s.mode, slot: s.slot, note: document.getElementById('note')?.value || '' })
    .then(r => r.text()).then(t => { document.body.innerHTML = t; }); };
"""
        html = """<h1>Bestel je groentebox</h1><form id="f"><label>Box <select name="box"><option>Kies een box</option><option>Kleine box</option><option>Weekbox</option><option>Familiebox</option></select></label>
<div id="sec"></div><div style="height:500px"></div><button type="submit" id="submit">Bestelling plaatsen</button><div style="height:20px"></div></form>
<div style="position:fixed;left:0;right:0;bottom:0;height:90px;background:#222;color:#fff;padding:12px">Wij gebruiken cookies om de site te verbeteren. <button onclick="this.parentNode.remove()">Prima</button></div>"""
        return site.page("Bestellen – Groentebox", html, script)
    if req.path == "/order" and req.method == "POST":
        f = req.form
        site.log("order", box=f.get("box"), mode=f.get("mode"), slot=f.get("slot"), note=f.get("note"))
        return 200, {}, "<h1>Bedankt!</h1><p>Je bestelling GB-5531 is geplaatst.</p>"
    return None
