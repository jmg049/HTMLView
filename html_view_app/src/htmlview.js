// Defines window.htmlview, the page's end of the message channel. The viewer fills in
// __BASE__, __TOKEN__ and __HOSTS__ and runs this before the page's own scripts.
(() => {
  if (window.top !== window || window.htmlview) return;
  const hosts = __HOSTS__;
  const trusted = location.protocol === "data:" || location.protocol === "file:" ||
    hosts.includes(location.hostname.toLowerCase());
  // The viewer checks every request as well; this keeps the token out of other pages.
  if (!trusted) return;

  const base = "__BASE__";
  const token = "__TOKEN__";
  const arrayTypes = {
    1: Int8Array, 2: Uint8Array, 3: Int16Array, 4: Uint16Array,
    5: Int32Array, 6: Uint32Array, 7: Float32Array, 8: Float64Array,
  };
  const messageHandlers = [];
  const arrayHandlers = [];
  const text = new TextDecoder();
  let polling = false;
  let closed = false;

  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

  function call(handler, args) {
    try {
      handler(...args);
    } catch (e) {
      console.error("htmlview handler failed:", e);
    }
  }

  // A batch is frames back to back; see html_view_shared::channel for the layout.
  function dispatch(buffer) {
    const view = new DataView(buffer);
    let at = 0;
    while (at + 16 <= buffer.byteLength) {
      const frameLen = view.getUint32(at, true);
      const dataLen = view.getUint32(at + 4, true);
      const kind = view.getUint8(at + 8);
      const element = view.getUint8(at + 9);
      const nameLen = view.getUint16(at + 12, true);
      if (frameLen < 16 || at + frameLen > buffer.byteLength) break;
      const name = text.decode(new Uint8Array(buffer, at + 16, nameLen));
      const dataAt = at + ((16 + nameLen + 7) & ~7);
      if (kind === 1) {
        const value = JSON.parse(text.decode(new Uint8Array(buffer, dataAt, dataLen)));
        for (const h of messageHandlers) call(h, [value]);
      } else if (kind === 2 && arrayTypes[element]) {
        const Type = arrayTypes[element];
        const array = new Type(buffer, dataAt, dataLen / Type.BYTES_PER_ELEMENT);
        for (const h of arrayHandlers) call(h, [name, array]);
      }
      at += frameLen;
    }
  }

  // Ask for the next batch only after the last one is handled, so a slow page is never
  // flooded. The viewer holds each request open until it has something to send.
  async function poll() {
    polling = true;
    let wait = 50;
    while (!closed) {
      try {
        const response = await fetch(base + "channel/recv?t=" + token);
        if (response.status === 200) {
          dispatch(await response.arrayBuffer());
          wait = 50;
          continue;
        }
        if (response.status === 204) continue;
        if (response.status === 410) {
          closed = true;
          break;
        }
      } catch (e) {
        // The viewer may be starting up or shutting down; try again shortly.
      }
      await sleep(wait);
      wait = Math.min(wait * 2, 2000);
    }
    polling = false;
  }

  function start() {
    if (!polling && !closed) poll();
  }

  window.htmlview = Object.freeze({
    onMessage(handler) {
      messageHandlers.push(handler);
      start();
    },
    onArray(handler) {
      arrayHandlers.push(handler);
      start();
    },
    async send(value) {
      const response = await fetch(base + "channel/send?t=" + token, {
        method: "POST",
        headers: { "Content-Type": "text/plain" },
        body: JSON.stringify(value),
      });
      if (response.status === 410) closed = true;
      if (!response.ok) {
        throw new Error("htmlview.send: " + response.status + " " + (await response.text()));
      }
    },
    get closed() {
      return closed;
    },
  });
})();
