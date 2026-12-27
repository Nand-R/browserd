// A page whose `load` never fires: an async script that never finishes (DOMContentLoaded does).
// Usage: node hang.mjs <port>
import http from "node:http";
const port = Number(process.argv[2] || 8765);
http.createServer((req, res) => {
  if (req.url.startsWith("/hang")) {
    res.writeHead(200, { "content-type": "text/javascript" });
    res.write("// "); // a few bytes, then nothing, ever
    return;
  }
  res.writeHead(200, { "content-type": "text/html" });
  res.end(`<!doctype html><title>Never loads</title><h1>Hanging subresource</h1>
<a href="/next">Next page</a><button>Press me</button><script async src="/hang.js?${Date.now()}"></script>`);
}).listen(port, "127.0.0.1", () => console.log("hang on", port));
