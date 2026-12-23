// Host environment for the Postman sandbox. Runs before the sandbox bundle, which removes every
// global it does not allow. `host` is supplied by crates/harkara-script.
(function (host) {
  const callbacks = new Map();
  let nextTimer = 1;
  const start = (fn, ms, args, repeat) => {
    const id = nextTimer++;
    ms = Math.max(0, Number(ms) || 0);
    callbacks.set(id, { run: () => fn(...args), ms, repeat });
    host.startTimer(id, ms);
    return id;
  };
  const stop = (id) => { callbacks.delete(id); };
  globalThis.setTimeout = (fn, ms, ...args) => start(fn, ms, args, false);
  globalThis.setInterval = (fn, ms, ...args) => start(fn, ms, args, true);
  globalThis.setImmediate = (fn, ...args) => start(fn, 0, args, false);
  globalThis.clearTimeout = globalThis.clearInterval = globalThis.clearImmediate = stop;

  const quiet = () => {};
  globalThis.console = { log: quiet, warn: quiet, error: quiet, info: quiet, debug: quiet, trace: quiet, clear: quiet };

  const define = (name, value) => {
    if (typeof globalThis[name] === 'undefined') {
      Object.defineProperty(globalThis, name, { value, writable: true, configurable: true, enumerable: false });
    }
  };

  define('TextEncoder', class TextEncoder {
    get encoding() { return 'utf-8'; }
    encode(text = '') { return new Uint8Array(host.encodeUtf8(String(text))); }
  });
  define('TextDecoder', class TextDecoder {
    constructor(label = 'utf-8') {
      if (!/^utf-?8$/i.test(label)) throw new RangeError(`TextDecoder: "${label}" is not supported`);
    }
    get encoding() { return 'utf-8'; }
    decode(data = new Uint8Array()) {
      const view = ArrayBuffer.isView(data) ? data : new Uint8Array(data);
      return host.decodeUtf8(Array.from(new Uint8Array(view.buffer, view.byteOffset, view.byteLength)));
    }
  });

  const bytesOf = (part) => {
    if (part instanceof Blob) return part.bytesSync();
    if (part instanceof ArrayBuffer) return new Uint8Array(part);
    if (ArrayBuffer.isView(part)) return new Uint8Array(part.buffer, part.byteOffset, part.byteLength);
    return new TextEncoder().encode(String(part));
  };
  class Blob {
    #bytes;
    constructor(parts = [], options = {}) {
      this.#bytes = Uint8Array.from([...parts].flatMap((p) => Array.from(bytesOf(p))));
      this.type = String(options.type || '').toLowerCase();
    }
    get size() { return this.#bytes.length; }
    bytesSync() { return this.#bytes; }
    async arrayBuffer() { return this.#bytes.slice().buffer; }
    async text() { return new TextDecoder().decode(this.#bytes); }
    slice(start, end, type) { return new Blob([this.#bytes.slice(start, end)], { type }); }
  }
  define('Blob', Blob);
  define('File', class File extends Blob {
    constructor(parts, name, options = {}) {
      super(parts, options);
      this.name = String(name);
      this.lastModified = options.lastModified ?? Date.now();
    }
  });

  const getRandomValues = (view) => {
    const bytes = host.randomBytes(view.byteLength);
    new Uint8Array(view.buffer, view.byteOffset, view.byteLength).set(bytes);
    return view;
  };
  define('crypto', {
    getRandomValues,
    randomUUID() {
      const b = getRandomValues(new Uint8Array(16));
      b[6] = (b[6] & 0x0f) | 0x40;
      b[8] = (b[8] & 0x3f) | 0x80;
      const hex = Array.from(b, (x) => x.toString(16).padStart(2, '0')).join('');
      return hex.replace(/^(.{8})(.{4})(.{4})(.{4})(.{12})$/, '$1-$2-$3-$4-$5');
    },
    subtle: {
      async digest(algorithm, data) {
        const view = ArrayBuffer.isView(data) ? data : new Uint8Array(data);
        const bytes = Array.from(new Uint8Array(view.buffer, view.byteOffset, view.byteLength));
        const out = host.digest(String(algorithm.name || algorithm).toUpperCase(), bytes);
        if (!out) throw new Error(`Unrecognized algorithm name: ${algorithm.name || algorithm}`);
        return new Uint8Array(out).buffer;
      },
    },
  });

  define('structuredClone', function structuredClone(value) {
    const seen = new Map();
    const copy = (v) => {
      if (typeof v === 'function' || typeof v === 'symbol') throw new TypeError('the value could not be cloned');
      if (v === null || typeof v !== 'object') return v;
      if (seen.has(v)) return seen.get(v);
      if (v instanceof Date) return new Date(v);
      if (v instanceof RegExp) return new RegExp(v.source, v.flags);
      if (v instanceof ArrayBuffer) return v.slice(0);
      if (ArrayBuffer.isView(v)) return new v.constructor(v);
      const out = Array.isArray(v) ? [] : v instanceof Map ? new Map() : v instanceof Set ? new Set()
        : v instanceof Error ? new v.constructor(v.message) : {};
      seen.set(v, out);
      if (v instanceof Map) v.forEach((x, k) => out.set(copy(k), copy(x)));
      else if (v instanceof Set) v.forEach((x) => out.add(copy(x)));
      else Object.keys(v).forEach((k) => { out[k] = copy(v[k]); });
      return out;
    };
    return copy(value);
  });

  class URLSearchParams {
    #list = [];
    #changed;
    constructor(init = '', changed = () => {}) {
      this.#changed = changed;
      if (typeof init === 'string') {
        const decode = (s) => {
          s = s.replace(/\+/g, ' ');
          try { return decodeURIComponent(s); } catch (_) { return s; }
        };
        this.#list = init.replace(/^\?/, '').split('&').filter(Boolean).map((part) => {
          const i = part.indexOf('=');
          return i < 0 ? [decode(part), ''] : [decode(part.slice(0, i)), decode(part.slice(i + 1))];
        });
      } else {
        const entries = typeof init[Symbol.iterator] === 'function' ? [...init] : Object.entries(init);
        this.#list = entries.map(([k, v]) => [String(k), String(v)]);
      }
    }
    get size() { return this.#list.length; }
    append(k, v) { this.#list.push([String(k), String(v)]); this.#changed(this); }
    delete(k) { this.#list = this.#list.filter((e) => e[0] !== k); this.#changed(this); }
    get(k) { const e = this.#list.find((x) => x[0] === k); return e ? e[1] : null; }
    getAll(k) { return this.#list.filter((e) => e[0] === k).map((e) => e[1]); }
    has(k) { return this.#list.some((e) => e[0] === k); }
    set(k, v) {
      const i = this.#list.findIndex((e) => e[0] === k);
      if (i < 0) return this.append(k, v);
      this.#list = this.#list.filter((e, j) => j <= i || e[0] !== k);
      this.#list[i] = [k, String(v)];
      this.#changed(this);
    }
    sort() { this.#list.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0)); this.#changed(this); }
    forEach(fn, self) { this.#list.forEach(([k, v]) => fn.call(self, v, k, this)); }
    keys() { return this.#list.map((e) => e[0])[Symbol.iterator](); }
    values() { return this.#list.map((e) => e[1])[Symbol.iterator](); }
    entries() { return this.#list.map((e) => [...e])[Symbol.iterator](); }
    [Symbol.iterator]() { return this.entries(); }
    toString() {
      const encode = (s) => encodeURIComponent(s).replace(/%20/g, '+')
        .replace(/[!'()~]/g, (c) => '%' + c.charCodeAt(0).toString(16).toUpperCase());
      return this.#list.map(([k, v]) => `${encode(k)}=${encode(v)}`).join('&');
    }
  }
  define('URLSearchParams', URLSearchParams);
  define('URL', class URL {
    #parts;
    #params;
    constructor(url, base) {
      const parts = host.parseUrl(String(url), base === undefined ? undefined : String(base));
      if (!parts) throw new TypeError('Invalid URL');
      this.#load(JSON.parse(parts));
    }
    #load(parts) {
      this.#parts = parts;
      this.#params = new URLSearchParams(parts.search, (p) => { this.search = p.toString(); });
    }
    #set(name, value) {
      const parts = host.setUrlPart(this.#parts.href, name, String(value));
      if (!parts) return;
      const params = this.#params;
      this.#load(JSON.parse(parts));
      if (name === 'search' && params.toString() === String(value)) this.#params = params;
    }
    static canParse(url, base) { try { return Boolean(new this(url, base)); } catch (_) { return false; } }
    get searchParams() { return this.#params; }
    get origin() { return this.#parts.origin; }
    get href() { return this.#parts.href; }
    set href(v) { this.#load(JSON.parse(host.parseUrl(String(v)))); }
    get protocol() { return this.#parts.protocol; }
    set protocol(v) { this.#set('protocol', v); }
    get username() { return this.#parts.username; }
    set username(v) { this.#set('username', v); }
    get password() { return this.#parts.password; }
    set password(v) { this.#set('password', v); }
    get host() { return this.#parts.host; }
    set host(v) { this.#set('host', v); }
    get hostname() { return this.#parts.hostname; }
    set hostname(v) { this.#set('hostname', v); }
    get port() { return this.#parts.port; }
    set port(v) { this.#set('port', v); }
    get pathname() { return this.#parts.pathname; }
    set pathname(v) { this.#set('pathname', v); }
    get search() { return this.#parts.search; }
    set search(v) { this.#set('search', v); }
    get hash() { return this.#parts.hash; }
    set hash(v) { this.#set('hash', v); }
    toString() { return this.href; }
    toJSON() { return this.href; }
  });

  // Returned to the host; never reachable from scripts.
  return {
    fire(id) {
      const timer = callbacks.get(id);
      if (!timer) return;
      if (timer.repeat) host.startTimer(id, timer.ms); else callbacks.delete(id);
      timer.run();
    },
    // Used by the patched bundle, see PATCHES in crates/harkara-script.
    bodies: {
      body: (index, Buffer) => Buffer.from(host.body(index)),
      isUtf8: (charset) => charset === undefined || /^utf-?8$/i.test(charset),
      // `iconv` drops a byte order mark, `Buffer` keeps it.
      text: (buffer, charset) => host.text(new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength), charset !== undefined),
    },
    finish(bridge, dispatch) {
      return {
        dispatch,
        uncaught(error) {
          if (bridge.listeners('uncaughtException').length) bridge.emit('uncaughtException', error);
        },
      };
    },
  };
})
