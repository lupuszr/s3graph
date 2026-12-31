// Only the temporary store spawned by bench-run is reachable. Keep the signed
// Host header intact. Never log request headers, object keys or RDF bodies.
import https from 'node:https';
import {readFileSync} from 'node:fs';
import {createInterface} from 'node:readline';
const [, , target, backend] = process.argv;
if (!/^https:\/\/127\.0\.0\.1:\d+$/.test(target)) throw new Error('loopback only');
const port = Number(new URL(target).port);
if (port < 1025 || port === 9000) throw new Error('expected a disposable store');
const minio = backend === 'minio';
const tls = {
  key: readFileSync(minio ? 'tls/private.key' : 'tls/rustfs_key.pem'),
  cert: readFileSync(minio ? 'tls/public.crt' : 'tls/rustfs_cert.pem'),
};
const agent = new https.Agent({keepAlive: true, ca: readFileSync('ca.crt')});
const counts = {GET:0, PUT:0, DELETE:0, HEAD:0, LIST:0, sent:0, received:0, errors:0};
let delay = 0;
const proxy = https.createServer(tls, (req, res) => {
  const method = req.method === 'GET' && /[?&]list-type=2/.test(req.url) ? 'LIST' : req.method;
  counts[method] = (counts[method] ?? 0) + 1;
  const forward = () => {
    const dest = https.request({
      agent, hostname:'127.0.0.1', port, method:req.method, path:req.url, headers:req.headers,
    }, reply => {
      if (reply.statusCode >= 500) counts.errors++;
      res.writeHead(reply.statusCode, reply.headers);
      reply.on('data', b => counts.received += b.length);
      reply.on('error', () => res.destroy());
      reply.pipe(res);
    });
    dest.on('error', () => { counts.errors++; res.destroy(); });
    req.on('data', b => counts.sent += b.length);
    req.on('error', () => dest.destroy());
    req.pipe(dest);
  };
  if (delay) setTimeout(forward, delay); else forward();
});
proxy.listen(0, '127.0.0.1', () => console.log(proxy.address().port));
createInterface({input:process.stdin})
  .on('line', input => {delay = Number(input); console.log(JSON.stringify(counts));})
  .on('close', () => process.exit(0));
