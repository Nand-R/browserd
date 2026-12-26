// Holds a CDP session on one tab with Network.emulateNetworkConditions until killed.
// Usage: node throttle.mjs <browser-ws> <targetId> <latencyMs> <downBytesPerSec> <upBytesPerSec>
// Never sends Runtime.enable.
const [ws, target, latency, down, up, cache] = process.argv.slice(2);
const s = new WebSocket(ws);
let id = 0;
const waiters = new Map();
const call = (method, params = {}, sessionId) =>
  new Promise((res, rej) => {
    const i = ++id;
    waiters.set(i, { res, rej });
    s.send(JSON.stringify({ id: i, method, params, ...(sessionId ? { sessionId } : {}) }));
  });
s.onmessage = (e) => {
  const m = JSON.parse(e.data);
  const w = m.id && waiters.get(m.id);
  if (w) { waiters.delete(m.id); m.error ? w.rej(new Error(JSON.stringify(m.error))) : w.res(m.result); }
};
s.onopen = async () => {
  try {
    const { sessionId } = await call("Target.attachToTarget", { targetId: target, flatten: true });
    await call("Network.enable", {}, sessionId);
    await call("Network.setCacheDisabled", { cacheDisabled: cache !== "warm" }, sessionId);
    await call("Network.emulateNetworkConditions", {
      offline: false, latency: Number(latency), downloadThroughput: Number(down), uploadThroughput: Number(up),
    }, sessionId);
    console.log("throttled");
  } catch (err) { console.error(String(err)); process.exit(1); }
};
s.onclose = () => process.exit(0);
process.on("SIGTERM", () => { s.close(); process.exit(0); });
