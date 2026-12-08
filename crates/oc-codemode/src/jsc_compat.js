(() => {
  const g = globalThis;

  if (!g.URLSearchParams) {
    const data = new WeakMap();
    const decode = (value) => {
      try {
        return decodeURIComponent(String(value).replace(/\+/g, " "));
      } catch {
        return String(value).replace(/\+/g, " ").replace(/%([0-9a-f]{2})/gi, (_, hex) =>
          String.fromCharCode(parseInt(hex, 16)),
        );
      }
    };
    const encode = (value) =>
      encodeURIComponent(String(value))
        .replace(/[!'()*]/g, (char) => `%${char.charCodeAt(0).toString(16).toUpperCase()}`)
        .replace(/%20/g, "+");
    class URLSearchParamsPolyfill {
      constructor(init = "") {
        let pairs = [];
        if (typeof init === "string") {
          const input = init.startsWith("?") ? init.slice(1) : init;
          if (input) {
            pairs = input.split("&").filter(Boolean).map((entry) => {
              const index = entry.indexOf("=");
              return index < 0
                ? [decode(entry), ""]
                : [decode(entry.slice(0, index)), decode(entry.slice(index + 1))];
            });
          }
        } else if (init != null && typeof init[Symbol.iterator] === "function") {
          for (const entry of init) {
            if (entry == null || typeof entry[Symbol.iterator] !== "function") {
              throw new TypeError("Each query pair must be an iterable object.");
            }
            const pair = Array.from(entry);
            if (pair.length !== 2) throw new TypeError("Each query pair must contain two items.");
            pairs.push([String(pair[0]), String(pair[1])]);
          }
        } else if (init && typeof init === "object") {
          pairs = Object.keys(init).map((key) => [key, String(init[key])]);
        }
        data.set(this, pairs);
      }
      append(name, value) { data.get(this).push([String(name), String(value)]); }
      delete(name, value) {
        const key = String(name);
        const pairs = data.get(this);
        const withValue = arguments.length > 1;
        for (let i = pairs.length - 1; i >= 0; i--) {
          if (pairs[i][0] === key && (!withValue || pairs[i][1] === String(value))) pairs.splice(i, 1);
        }
      }
      get(name) { return data.get(this).find(([key]) => key === String(name))?.[1] ?? null; }
      getAll(name) { return data.get(this).filter(([key]) => key === String(name)).map(([, value]) => value); }
      has(name, value) {
        const key = String(name);
        return data.get(this).some(([itemKey, itemValue]) =>
          itemKey === key && (arguments.length < 2 || itemValue === String(value)),
        );
      }
      set(name, value) {
        const key = String(name), item = String(value), pairs = data.get(this);
        const index = pairs.findIndex(([itemKey]) => itemKey === key);
        if (index < 0) pairs.push([key, item]);
        else {
          pairs[index][1] = item;
          for (let i = pairs.length - 1; i > index; i--) if (pairs[i][0] === key) pairs.splice(i, 1);
        }
      }
      sort() { data.get(this).sort((a, b) => a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0); }
      forEach(callback, thisArg) {
        if (typeof callback !== "function") throw new TypeError("callback must be a function");
        for (const [key, value] of data.get(this).slice()) callback.call(thisArg, value, key, this);
      }
      entries() { return data.get(this).map((pair) => pair.slice())[Symbol.iterator](); }
      keys() { return data.get(this).map(([key]) => key)[Symbol.iterator](); }
      values() { return data.get(this).map(([, value]) => value)[Symbol.iterator](); }
      toString() { return data.get(this).map(([key, value]) => `${encode(key)}=${encode(value)}`).join("&"); }
      get size() { return data.get(this).length; }
      [Symbol.iterator]() { return this.entries(); }
    }
    g.URLSearchParams = URLSearchParamsPolyfill;
  }

  if (!g.Headers) {
    const data = new WeakMap();
    const namePattern = /^[!#$%&'*+.^_`|~0-9A-Za-z-]+$/;
    const normalize = (name) => {
      const key = String(name);
      if (!namePattern.test(key)) throw new TypeError("Invalid character in header field name.");
      return key.toLowerCase();
    };
    const valueOf = (value) => {
      const text = String(value).trim();
      if (/[\0-\x08\x0a-\x1f\x7f]/.test(text)) throw new TypeError("Invalid character in header field value.");
      return text;
    };
    class HeadersPolyfill {
      constructor(init = undefined) {
        const entries = [];
        data.set(this, entries);
        if (init == null) return;
        let pairs;
        if (init instanceof HeadersPolyfill) pairs = Array.from(init.entries());
        else if (typeof init[Symbol.iterator] === "function" && typeof init !== "string") pairs = Array.from(init);
        else pairs = Object.keys(init).map((key) => [key, init[key]]);
        for (const pair of pairs) {
          if (pair == null || typeof pair[Symbol.iterator] !== "function") throw new TypeError("Each header pair must be iterable.");
          const values = Array.from(pair);
          if (values.length !== 2) throw new TypeError("Each header pair must contain two items.");
          this.append(values[0], values[1]);
        }
      }
      append(name, value) {
        const key = normalize(name), item = valueOf(value), entries = data.get(this);
        const found = entries.find((entry) => entry[0] === key);
        if (found) found[1] += `, ${item}`; else entries.push([key, item]);
      }
      delete(name) {
        const key = normalize(name), entries = data.get(this);
        for (let i = entries.length - 1; i >= 0; i--) if (entries[i][0] === key) entries.splice(i, 1);
      }
      get(name) { return data.get(this).find(([key]) => key === normalize(name))?.[1] ?? null; }
      has(name) { return data.get(this).some(([key]) => key === normalize(name)); }
      set(name, value) {
        const key = normalize(name), item = valueOf(value), entries = data.get(this);
        const index = entries.findIndex(([itemKey]) => itemKey === key);
        if (index < 0) entries.push([key, item]);
        else {
          entries[index][1] = item;
          for (let i = entries.length - 1; i > index; i--) if (entries[i][0] === key) entries.splice(i, 1);
        }
      }
      forEach(callback, thisArg) {
        if (typeof callback !== "function") throw new TypeError("callback must be a function");
        for (const [key, value] of this.entries()) callback.call(thisArg, value, key, this);
      }
      entries() { return data.get(this).map((pair) => pair.slice())[Symbol.iterator](); }
      keys() { return data.get(this).map(([key]) => key)[Symbol.iterator](); }
      values() { return data.get(this).map(([, value]) => value)[Symbol.iterator](); }
      [Symbol.iterator]() { return this.entries(); }
      getSetCookie() {
        const value = data.get(this).find(([key]) => key === "set-cookie")?.[1];
        return value === undefined ? [] : value.split(/,\s*/);
      }
    }
    g.Headers = HeadersPolyfill;
  }
  if (g.Headers && !g.Headers.prototype.getSetCookie) {
    Object.defineProperty(g.Headers.prototype, "getSetCookie", {
      configurable: true,
      writable: true,
      value() {
        const value = this.get("set-cookie");
        return value === null ? [] : String(value).split(/,\s*/);
      },
    });
  }

  if (!g.TextEncoder) {
    const encodeText = (text) => {
      const bytes = [];
      for (let i = 0; i < text.length;) {
        let point = text.codePointAt(i);
        const units = point > 0xffff ? 2 : 1;
        if (point >= 0xd800 && point <= 0xdfff) point = 0xfffd;
        if (point <= 0x7f) bytes.push(point);
        else if (point <= 0x7ff) bytes.push(0xc0 | (point >> 6), 0x80 | (point & 0x3f));
        else if (point <= 0xffff) bytes.push(0xe0 | (point >> 12), 0x80 | ((point >> 6) & 0x3f), 0x80 | (point & 0x3f));
        else bytes.push(0xf0 | (point >> 18), 0x80 | ((point >> 12) & 0x3f), 0x80 | ((point >> 6) & 0x3f), 0x80 | (point & 0x3f));
        i += units;
      }
      return bytes;
    };
    class TextEncoderPolyfill {
      get encoding() { return "utf-8"; }
      encode(input = "") { return new Uint8Array(encodeText(String(input))); }
      encodeInto(input, destination) {
        const text = String(input), out = destination instanceof Uint8Array ? destination : new Uint8Array(destination.buffer, destination.byteOffset, destination.byteLength);
        let read = 0, written = 0;
        for (let i = 0; i < text.length;) {
          const point = text.codePointAt(i), units = point > 0xffff ? 2 : 1;
          const bytes = encodeText(text.slice(i, i + units));
          if (written + bytes.length > out.length) break;
          out.set(bytes, written); written += bytes.length; read += units; i += units;
        }
        return { read, written };
      }
    }
    g.TextEncoder = TextEncoderPolyfill;
  }

  if (!g.TextDecoder) {
    class TextDecoderPolyfill {
      constructor(label = "utf-8", options = {}) {
        const normalized = String(label).toLowerCase().replace(/[_\s]/g, "-");
        if (!["utf-8", "utf8", "unicode-1-1-utf-8"].includes(normalized)) throw new RangeError("The encoding label provided must be for UTF-8.");
        this.fatal = Boolean(options.fatal);
        this.ignoreBOM = Boolean(options.ignoreBOM);
        this._pending = [];
        this._bomSeen = false;
      }
      get encoding() { return "utf-8"; }
      get [Symbol.toStringTag]() { return "TextDecoder"; }
      decode(input = undefined, options = {}) {
        let bytes = [];
        if (input !== undefined && input !== null) {
          if (ArrayBuffer.isView(input)) bytes = Array.from(new Uint8Array(input.buffer, input.byteOffset, input.byteLength));
          else if (input instanceof ArrayBuffer) bytes = Array.from(new Uint8Array(input));
          else throw new TypeError("The provided value is not an ArrayBuffer or an ArrayBufferView.");
        }
        bytes = this._pending.concat(bytes);
        this._pending = [];
        const stream = Boolean(options.stream);
        let output = "";
        for (let i = 0; i < bytes.length;) {
          const first = bytes[i];
          if (first <= 0x7f) { output += String.fromCharCode(first); i++; continue; }
          let count, point, minimum;
          if (first >= 0xc2 && first <= 0xdf) { count = 2; point = first & 0x1f; minimum = 0x80; }
          else if (first >= 0xe0 && first <= 0xef) { count = 3; point = first & 0x0f; minimum = 0x800; }
          else if (first >= 0xf0 && first <= 0xf4) { count = 4; point = first & 0x07; minimum = 0x10000; }
          else { if (this.fatal) throw new TypeError("The encoded data was not valid for encoding utf-8."); output += "\ufffd"; i++; continue; }
          if (i + count > bytes.length) {
            if (stream) { this._pending = bytes.slice(i); break; }
            if (this.fatal) throw new TypeError("The encoded data was not valid for encoding utf-8.");
            output += "\ufffd"; break;
          }
          let valid = true;
          for (let j = 1; j < count; j++) {
            const next = bytes[i + j];
            if ((next & 0xc0) !== 0x80) { valid = false; break; }
            point = (point << 6) | (next & 0x3f);
          }
          if (!valid || point < minimum || point > 0x10ffff || (point >= 0xd800 && point <= 0xdfff)) {
            if (this.fatal) throw new TypeError("The encoded data was not valid for encoding utf-8.");
            output += "\ufffd"; i++; continue;
          }
          output += String.fromCodePoint(point); i += count;
        }
        if (!stream) this._pending = [];
        if (!this._bomSeen) {
          this._bomSeen = true;
          if (!this.ignoreBOM && output.startsWith("\ufeff")) output = output.slice(1);
        }
        return output;
      }
    }
    g.TextDecoder = TextDecoderPolyfill;
  }

  if (!g.structuredClone) {
    const cloneError = (description) => new TypeError(`DataCloneError: ${description} could not be cloned.`);
    const errorConstructors = new Set([
      "Error", "EvalError", "RangeError", "ReferenceError", "SyntaxError", "TypeError", "URIError", "AggregateError",
    ]);
    const cloneValue = (value, seen) => {
      if (value === null || (typeof value !== "object" && typeof value !== "function")) {
        if (typeof value === "symbol") throw cloneError("a symbol");
        return value;
      }
      if (typeof value === "function") throw cloneError("a function");
      if (seen.has(value)) return seen.get(value);

      if (value instanceof WeakMap) throw cloneError("a WeakMap");
      if (value instanceof WeakSet) throw cloneError("a WeakSet");
      if (typeof Promise !== "undefined" && value instanceof Promise) throw cloneError("a Promise");

      if (value instanceof Date) {
        const copy = new Date(value.getTime());
        seen.set(value, copy);
        return copy;
      }
      if (value instanceof RegExp) {
        const copy = new RegExp(value.source, value.flags);
        copy.lastIndex = 0;
        seen.set(value, copy);
        return copy;
      }
      if (value instanceof ArrayBuffer) {
        const copy = value.slice(0);
        seen.set(value, copy);
        return copy;
      }
      if (ArrayBuffer.isView(value)) {
        const buffer = cloneValue(value.buffer, seen);
        const copy = value instanceof DataView
          ? new DataView(buffer, value.byteOffset, value.byteLength)
          : new value.constructor(buffer, value.byteOffset, value.length);
        seen.set(value, copy);
        return copy;
      }
      if (value instanceof Map) {
        const copy = new Map();
        seen.set(value, copy);
        for (const [key, item] of value) copy.set(cloneValue(key, seen), cloneValue(item, seen));
        return copy;
      }
      if (value instanceof Set) {
        const copy = new Set();
        seen.set(value, copy);
        for (const item of value) copy.add(cloneValue(item, seen));
        return copy;
      }
      if (value instanceof Error) {
        const sourceName = value.name;
        const ErrorType = errorConstructors.has(sourceName) ? g[sourceName] : Error;
        const copy = sourceName === "AggregateError"
          ? new AggregateError([], value.message)
          : new ErrorType(value.message);
        seen.set(value, copy);
        if (Object.prototype.hasOwnProperty.call(value, "cause")) {
          Object.defineProperty(copy, "cause", { value: cloneValue(value.cause, seen), configurable: true, writable: true });
        }
        if (sourceName === "AggregateError") {
          const errors = value.errors == null ? [] : Array.from(value.errors, (item) => cloneValue(item, seen));
          Object.defineProperty(copy, "errors", { value: errors, configurable: true, writable: true });
        }
        return copy;
      }

      const copy = Array.isArray(value) ? new Array(value.length) : {};
      seen.set(value, copy);
      for (const key of Object.keys(value)) copy[key] = cloneValue(value[key], seen);
      return copy;
    };
    g.structuredClone = function structuredClone(value) {
      if (arguments.length === 0) throw new TypeError("structuredClone requires 1 argument");
      return cloneValue(value, new Map());
    };
  }

  if (!g.atob) {
    const alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    g.atob = function atob(input) {
      if (arguments.length === 0) throw new TypeError("atob requires 1 argument (a string)");
      let encoded = String(input).replace(/[\t\n\f\r ]/g, "");
      const firstPadding = encoded.indexOf("=");
      if (firstPadding >= 0) {
        const padding = encoded.length - firstPadding;
        const validPadding = (padding === 1 && firstPadding % 4 === 3) || (padding === 2 && firstPadding % 4 === 2);
        if (
          !validPadding ||
          encoded.length % 4 !== 0 ||
          encoded.slice(firstPadding) !== "=".repeat(padding)
        ) {
          throw new TypeError("The string contains invalid characters.");
        }
        encoded = encoded.slice(0, firstPadding);
      }
      if (encoded.length % 4 === 1) throw new TypeError("The string contains invalid characters.");
      const values = [];
      for (const char of encoded) {
        const value = alphabet.indexOf(char);
        if (value < 0) throw new TypeError("The string contains invalid characters.");
        values.push(value);
      }
      let output = "";
      for (let i = 0; i < values.length; i += 4) {
        const a = values[i], b = values[i + 1], c = values[i + 2], d = values[i + 3];
        output += String.fromCharCode((a << 2) | (b >> 4));
        if (c !== undefined) output += String.fromCharCode(((b & 15) << 4) | (c >> 2));
        if (d !== undefined) output += String.fromCharCode(((c & 3) << 6) | d);
      }
      return output;
    };
  }

  if (!Map.prototype.getOrInsert) {
    Object.defineProperty(Map.prototype, "getOrInsert", {
      configurable: true,
      writable: true,
      value(key, defaultValue) {
        if (!this.has(key)) this.set(key, defaultValue);
        return this.get(key);
      },
    });
  }
  if (!Map.prototype.getOrInsertComputed) {
    Object.defineProperty(Map.prototype, "getOrInsertComputed", {
      configurable: true,
      writable: true,
      value(key, callback) {
        if (!this.has(key)) {
          if (typeof callback !== "function") throw new TypeError("callback must be a function");
          this.set(key, callback(key));
        }
        return this.get(key);
      },
    });
  }
  if (!WeakMap.prototype.getOrInsert) {
    Object.defineProperty(WeakMap.prototype, "getOrInsert", {
      configurable: true,
      writable: true,
      value(key, defaultValue) {
        if (!this.has(key)) this.set(key, defaultValue);
        return this.get(key);
      },
    });
  }
  if (!WeakMap.prototype.getOrInsertComputed) {
    Object.defineProperty(WeakMap.prototype, "getOrInsertComputed", {
      configurable: true,
      writable: true,
      value(key, callback) {
        if (!this.has(key)) {
          if (typeof callback !== "function") throw new TypeError("callback must be a function");
          this.set(key, callback(key));
        }
        return this.get(key);
      },
    });
  }

  {
    const setLike = (other) => {
      if (other === null || (typeof other !== "object" && typeof other !== "function")) {
        throw new TypeError("The argument must be an object.");
      }
      const size = Number(other.size);
      if (!Number.isFinite(size) || size < 0) throw new RangeError("The set-like size must be a non-negative number.");
      if (typeof other.has !== "function" || typeof other.keys !== "function") {
        throw new TypeError("The argument must be set-like.");
      }
      return { size, has: other.has, keys: other.keys };
    };
    const defineSetMethod = (name, method) => {
      Object.defineProperty(Set.prototype, name, { configurable: true, writable: true, value: method });
    };
    defineSetMethod("union", function (other) {
      const record = setLike(other), result = new Set(this);
      for (const value of record.keys.call(other)) result.add(value);
      return result;
    });
    defineSetMethod("intersection", function (other) {
      const record = setLike(other), result = new Set();
      if (this.size <= record.size) {
        for (const value of this) if (record.has.call(other, value)) result.add(value);
      } else {
        for (const value of record.keys.call(other)) if (this.has(value)) result.add(value);
      }
      return result;
    });
    defineSetMethod("difference", function (other) {
      const record = setLike(other), result = new Set(this);
      if (this.size <= record.size) {
        for (const value of this) if (record.has.call(other, value)) result.delete(value);
      } else {
        for (const value of record.keys.call(other)) result.delete(value);
      }
      return result;
    });
    defineSetMethod("symmetricDifference", function (other) {
      const record = setLike(other), result = new Set(this);
      for (const value of record.keys.call(other)) {
        if (result.has(value)) result.delete(value); else result.add(value);
      }
      return result;
    });
    defineSetMethod("isSubsetOf", function (other) {
      const record = setLike(other);
      if (this.size > record.size) return false;
      for (const value of this) if (!record.has.call(other, value)) return false;
      return true;
    });
    defineSetMethod("isSupersetOf", function (other) {
      const record = setLike(other);
      if (this.size < record.size) return false;
      for (const value of record.keys.call(other)) if (!this.has(value)) return false;
      return true;
    });
    defineSetMethod("isDisjointFrom", function (other) {
      const record = setLike(other);
      if (this.size <= record.size) {
        for (const value of this) if (record.has.call(other, value)) return false;
      } else {
        for (const value of record.keys.call(other)) if (this.has(value)) return false;
      }
      return true;
    });
  }

  if (!g.btoa) {
    const base64Alphabet = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    g.btoa = function btoa(input) {
      if (arguments.length === 0) throw new TypeError("btoa requires 1 argument (a string)");
      const source = String(input);
      const bytes = [];
      for (let i = 0; i < source.length; i++) {
        const byte = source.charCodeAt(i);
        if (byte > 0xff) throw new TypeError("The string contains invalid characters.");
        bytes.push(byte);
      }
      let output = "";
      for (let i = 0; i < bytes.length; i += 3) {
        const a = bytes[i], b = bytes[i + 1], c = bytes[i + 2];
        output += base64Alphabet[a >> 2];
        output += base64Alphabet[((a & 3) << 4) | ((b ?? 0) >> 4)];
        output += b === undefined ? "=" : base64Alphabet[((b & 15) << 2) | ((c ?? 0) >> 6)];
        output += c === undefined ? "=" : base64Alphabet[c & 63];
      }
      return output;
    };
  }

  const secureRandom = g.__opencode_rs_crypto_random;
  delete g.__opencode_rs_crypto_random;
  if (!g.crypto && typeof secureRandom === "function") {
    const crypto = {};
    Object.defineProperty(crypto, Symbol.toStringTag, { value: "Crypto" });
    Object.defineProperties(crypto, {
      getRandomValues: {
        configurable: true,
        writable: true,
        value: function getRandomValues(target) {
          if (!(target instanceof Uint8Array)) {
            const received = target === undefined ? "undefined"
              : target === null ? "null"
              : Array.isArray(target) ? "an array"
              : typeof target === "object" ? "a data object"
              : `a ${typeof target}`;
            throw new TypeError(`crypto.getRandomValues expects a Uint8Array, received ${received}.`);
          }
          target.set(secureRandom(target.length));
          return target;
        },
      },
      randomUUID: {
        configurable: true,
        writable: true,
        value: function randomUUID() {
          const bytes = secureRandom(16);
          bytes[6] = (bytes[6] & 0x0f) | 0x40;
          bytes[8] = (bytes[8] & 0x3f) | 0x80;
          const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
          return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
        },
      },
    });
    g.crypto = crypto;
  }
})();
