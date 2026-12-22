// Small HTTP helpers shared by the offer relay and the account routes.

const MAX_BODY = 64 * 1024;

export function reply(res, status, body, type = 'text/plain; charset=utf-8') {
  if (res.writableEnded || res.destroyed) return;
  res.writeHead(status, { 'Content-Type': type });
  res.end(body);
}

export class HttpError extends Error {
  constructor(status, body) {
    super(body);
    this.status = status;
  }
}

export function readBody(req) {
  if (Number(req.headers['content-length']) > MAX_BODY) return Promise.reject(new HttpError(413, 'too big'));
  return new Promise((resolve, reject) => {
    const chunks = [];
    let size = 0;
    req.on('data', (c) => {
      size += c.length;
      if (size > MAX_BODY) {
        req.pause();
        reject(new HttpError(413, 'too big'));
      } else chunks.push(c);
    });
    req.on('end', () => resolve(Buffer.concat(chunks).toString('utf8')));
    req.on('error', () => reject(new HttpError(400, 'aborted'))); // viewer went away mid-upload: not a server error
  });
}
