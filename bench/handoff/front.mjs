// Prints the URL of the tab that is in front, or acts like Nand/another agent:
//   node front.mjs <port>                 which tab is in front (with XDISPLAY set, checked with X
//                                         when no page has the keyboard: see below)
//   node front.mjs <port> popup           the front tab opens a sign-in popup (with opener)
//   node front.mjs <port> activate <text> brings the tab whose URL contains <text> to the front
//   node front.mjs <port> shrink <text>   makes that tab's window 500x550 at (100,160), as a sized popup
//   node front.mjs <port> pick <text>     that tab becomes one big file input (he clicks it)
//   node front.mjs <port> openpick <text> the same, and the page opens the picker itself (as an agent's click)
//   node front.mjs <port> picked <text>   prints the name of the file he picked there
//   node front.mjs <port> cmdv           paste in the live viewer with left Command held
//   node front.mjs <port> field <text>    that tab becomes one focused text field
//   node front.mjs <port> value <text>    prints what was typed into it
//   node front.mjs <port> eval <text> <js> prints <js> evaluated in that tab
//   node front.mjs <port> alert <text>    that tab opens a confirm() once it gets focus (agent-browser leaves those open)
import { execFileSync } from "node:child_process";
const [port, cmd, arg, js] = process.argv.slice(2);
const pages = (await (await fetch(`http://127.0.0.1:${port}/json`)).json()).filter(p => p.type === "page");
const send = (p, method, params = {}) => new Promise(res => {
  const ws = new WebSocket(p.webSocketDebuggerUrl);
  ws.onopen = () => ws.send(JSON.stringify({ id: 1, method, params }));
  ws.onmessage = m => { res(JSON.parse(m.data).result); ws.close(); };
  setTimeout(() => { res(null); ws.close(); }, 2000);
});
const evalIn = async (p, expression) => (await send(p, "Runtime.evaluate", { expression, returnByValue: true, userGesture: true }))?.result?.value;
if (cmd === "activate") {
  await send(pages.find(p => p.url.includes(arg)), "Page.bringToFront");
  process.exit(0);
}
if (cmd === "shrink") { // browser-level calls: the browser endpoint, not the tab's
  const { webSocketDebuggerUrl } = await (await fetch(`http://127.0.0.1:${port}/json/version`)).json();
  const { windowId } = await send({ webSocketDebuggerUrl }, "Browser.getWindowForTarget", { targetId: pages.find(p => p.url.includes(arg)).id });
  await send({ webSocketDebuggerUrl }, "Browser.setWindowBounds", { windowId, bounds: { left: 100, top: 160, width: 500, height: 550 } });
  process.exit(0);
}
if (cmd === "pick") {
  await evalIn(pages.find(p => p.url.includes(arg)), "document.body.innerHTML = '<input type=file id=f style=\\'position:fixed;inset:0;width:100vw;height:100vh\\'>', 1");
  process.exit(0);
}
if (cmd === "openpick") {
  await evalIn(pages.find(p => p.url.includes(arg)), "document.body.innerHTML = '<input type=file id=f>'; f.showPicker(), 1");
  process.exit(0);
}
if (cmd === "picked") {
  console.log(await evalIn(pages.find(p => p.url.includes(arg)), "f.files[0]?.name ?? 'none'"));
  process.exit(0);
}
if (cmd === "cmdv") {
  // Linux Chrome needs an explicit paste command to emulate Cmd+V.
  const view = pages.find(p => p.url.includes("/live/"));
  await evalIn(view, "Object.defineProperty(navigator, 'platform', { value: 'MacIntel', configurable: true })");
  const meta = { key: "Meta", code: "MetaLeft", location: 1, windowsVirtualKeyCode: 91 };
  await send(view, "Input.dispatchKeyEvent", { type: "rawKeyDown", ...meta, modifiers: 4 });
  await send(view, "Input.dispatchKeyEvent", { type: "rawKeyDown", key: "v", code: "KeyV", windowsVirtualKeyCode: 86, modifiers: 4, commands: ["paste"] });
  const holdCommandMs = 450;
  await new Promise(r => setTimeout(r, holdCommandMs));
  await send(view, "Input.dispatchKeyEvent", { type: "keyUp", ...meta, modifiers: 0 });
  await evalIn(view, "delete navigator.platform");
  process.exit(0);
}
if (cmd === "field") {
  await evalIn(pages.find(p => p.url.includes(arg)), "document.body.innerHTML = '<input id=k>'; k.focus(), 1");
  process.exit(0);
}
if (cmd === "value") {
  console.log(await evalIn(pages.find(p => p.url.includes(arg)), "k.value"));
  process.exit(0);
}
if (cmd === "eval") {
  console.log(await evalIn(pages.find(p => p.url.includes(arg)), js));
  process.exit(0);
}
if (cmd === "alert") { // the tab opens an alert, which takes the keyboard from every page
  await send(pages.find(p => p.url.includes(arg)), "Runtime.evaluate", { expression: "addEventListener('focus', () => confirm('x')), 1" });
  process.exit(0);
}
const visible = [];
// The visible tab that has focus, else the visible one (a ctrl+T tab's keyboard is in the address
// bar, so its page has no focus). A tab an agent keeps live also reports "visible".
// All at once: a tab stuck on a dialog takes the full 2 s timeout.
const states = await Promise.all(pages.map(async p => [p, await evalIn(p, "[document.visibilityState, document.hasFocus()]")]));
const focused = states.filter(([, s]) => s?.[0] === "visible" && s[1]).map(([p]) => p);
visible.push(...(focused.length ? focused : states.filter(([, s]) => s?.[0] === "visible").map(([p]) => p)));
// No page has the keyboard (his address bar, a dialog): every window's selected tab reports
// visible, covered or not. Ask X which window has the keyboard, telling windows apart by a token
// put in each tab's title (Chrome titles its window after the selected tab).
if (!focused.length && process.env.XDISPLAY && cmd !== "popup") {
  const saved = await Promise.all(visible.map(p => evalIn(p, "document.title")));
  await Promise.all(visible.map((p, i) => evalIn(p, `document.title = 'bxfront${i}x', 1`)));
  await new Promise(r => setTimeout(r, 300));
  const name = execFileSync("python3", [new URL("xname.py", import.meta.url).pathname, process.env.XDISPLAY]).toString().trim();
  await Promise.all(visible.map((p, i) => saved[i] == null ? null : evalIn(p, `document.title = ${JSON.stringify(saved[i])}, 1`)));
  const hit = visible.filter((p, i) => name.includes(`bxfront${i}x`));
  console.log(hit.length ? hit.map(p => p.url).join(" ") : `window "${name}"`);
  process.exit(0);
}
if (cmd === "popup") await evalIn(visible[0], "window.open('https://example.org/popup', 'signin', 'popup,width=500,height=600') && 1");
else console.log(visible.map(p => p.url).join(" ") || "none");
process.exit(0); // a tab that never answered keeps its socket open
