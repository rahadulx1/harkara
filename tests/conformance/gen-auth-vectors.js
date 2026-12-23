// Writes tests/golden/auth-vectors.json by calling Postman's own signing code with a fixed clock.
// The RSA key exists only for these tests. Usage: node gen-auth-vectors.js
const fs = require('fs'), path = require('path');
const NOW = Date.UTC(2024, 0, 2, 3, 4, 5);
const RealDate = Date;
global.Date = class extends RealDate { constructor(...a) { super(...(a.length ? a : [NOW])); } static now() { return NOW; } };
const sdk = require('postman-collection');
const createAuthInterface = require('postman-runtime/lib/authorizer/auth-interface');
const golden = path.resolve(__dirname, '../golden');
const rsa = fs.readFileSync(path.join(golden, 'test-rsa.pem'), 'utf8');
const lib = (n) => require(`postman-runtime/lib/authorizer/${n}`);

const get = { method: 'GET', url: 'http://Example.com:8080/a%20b/c?x=1&y=a%20b&x=0&e=' };
const post = { method: 'POST', url: 'https://api.example.com/v1//items/../z?q=%2F', header: [{ key: 'Content-Type', value: 'application/json; charset=utf-8' }, { key: 'X-B', value: ' two   words ' }], body: { mode: 'raw', raw: '{"a":"é"}' } };
const form = { method: 'POST', url: 'http://example.com/form', body: { mode: 'urlencoded', urlencoded: [{ key: 'b', value: 'x y&z' }, { key: 'a', value: "it's" }, { key: 'off', value: '1', disabled: true }] } };
const root = { method: 'GET', url: 'https://example.com' };
const requests = { get, post, form, root };

const digest = { username: 'u', password: 'p', realm: 'r', nonce: 'n0', clientNonce: 'c0', nonceCount: '00000001' };
const hawk = { authId: 'id', authKey: 'key', algorithm: 'sha256', nonce: 'abc', timestamp: '1700000000' };
const oauth = { consumerKey: 'ck', consumerSecret: 'c&s', token: 'tk', tokenSecret: 'ts', signatureMethod: 'HMAC-SHA1', timestamp: '1700000000', nonce: 'nn', version: '1.0', addParamsToHeader: true };
const aws = { accessKey: 'AK', secretKey: 'SK' };
const edge = { accessToken: 'at', clientToken: 'ct', clientSecret: 'cs', nonce: 'nn', timestamp: '20240102T03:04:05+0000' };
const jwt = { algorithm: 'HS256', secret: 's3cret', payload: '{"sub":"1","n":2}' };
const cases = [
  ['digest', digest], ['digest', { ...digest, qop: 'auth' }], ['digest', { ...digest, qop: 'auth-int', opaque: 'op' }],
  ['digest', { ...digest, algorithm: 'MD5-sess' }], ['digest', { ...digest, algorithm: 'SHA-256', qop: 'auth' }],
  ['digest', { ...digest, algorithm: 'SHA-256-sess', qop: 'auth' }], ['digest', { ...digest, algorithm: 'SHA-512-256' }], ['digest', { ...digest, algorithm: 'SHA-512-256-sess', qop: 'auth-int' }],
  ['hawk', hawk], ['hawk', { ...hawk, algorithm: 'sha1', extraData: 'a"b\\c', app: 'ap', delegation: 'dl' }], ['hawk', { ...hawk, includePayloadHash: true }],
  ['oauth1', oauth], ['oauth1', { ...oauth, addParamsToHeader: false }], ['oauth1', { ...oauth, signatureMethod: 'HMAC-SHA256', realm: 'R m', callback: 'http://cb/?a=1', verifier: 'v' }],
  ['oauth1', { ...oauth, signatureMethod: 'HMAC-SHA512', includeBodyHash: true }], ['oauth1', { ...oauth, signatureMethod: 'PLAINTEXT' }],
  ['oauth1', { ...oauth, signatureMethod: 'RSA-SHA1', privateKey: rsa }], ['oauth1', { ...oauth, signatureMethod: 'RSA-SHA256', privateKey: rsa, includeBodyHash: true }],
  ['oauth1', { ...oauth, token: '', tokenSecret: '', addEmptyParamsToSign: true }], ['oauth1', { ...oauth, token: '', disableHeaderEncoding: true }],
  ['aws4', aws], ['aws4', { ...aws, sessionToken: 'st/+=', region: 'eu-west-1', service: 's3' }], ['aws4', { ...aws, addAuthDataToQuery: true }], ['aws4', { ...aws, addAuthDataToQuery: true, sessionToken: 'st/+=', service: 's3' }],
  ['edgegrid', edge], ['edgegrid', { ...edge, timestamp: '', headersToSign: 'X-B, content-type', baseURL: 'https://base.example.net/x', maxBodySize: 4 }],
  ['jwt', jwt], ['jwt', { ...jwt, algorithm: 'HS512', isSecretBase64Encoded: true, secret: 'c2VjcmV0', header: '{"kid":"k","typ":"JWT"}', headerPrefix: 'Tok' }],
  ['jwt', { ...jwt, algorithm: 'HS384', addTokenTo: 'queryParam', queryParamKey: 'jw' }], ['jwt', { ...jwt, algorithm: 'RS256', privateKey: rsa, headerPrefix: '' }], ['jwt', { ...jwt, algorithm: 'RS512', privateKey: rsa }],
  ['asap', { alg: 'RS256', kid: 'k', iss: 'i', aud: 'a', privateKey: rsa, claims: '{"jti":"fixed","extra":[1]}' }], ['asap', { alg: 'RS384', kid: 'k', iss: 'i', aud: 'a', sub: 's', exp: '60', privateKey: rsa, claims: '{"jti":"fixed"}' }],
];

(async () => {
  const out = [];
  for (const [type, params] of cases) for (const [name, r] of Object.entries(requests)) {
    const request = new sdk.Request(JSON.parse(JSON.stringify(r)));
    const auth = new sdk.RequestAuth({ type, [type]: Object.entries(params).map(([key, value]) => ({ key, value, type: 'any' })) });
    const error = await new Promise((ok) => lib(type).sign(createAuthInterface(auth), request, ok));
    if (error) throw error;
    out.push({ type, params: { ...params, ...(params.privateKey ? { privateKey: '$RSA' } : {}) }, request: name,
      headers: request.headers.filter((h) => !h.disabled).map((h) => [h.key, h.value]), url: request.url.toString(),
      form: r === form ? request.body.urlencoded.filter((p) => !p.disabled).map((p) => [p.key, p.value]) : undefined });
  }
  fs.writeFileSync(path.join(golden, 'auth-vectors.json'), JSON.stringify({ now: NOW / 1000, requests, cases: out }, null, 1) + '\n');
  console.log(out.length, 'vectors');
})().catch((e) => { console.error(e); process.exit(1); });
