// The page script runs here on stand-ins for the browser: EventSource, fetch, DOMParser and the
// document. They cannot show a real parse or a real event stream, so tests/serve.rs covers the
// served script and the /events stream against the real server.
import assert from "node:assert/strict";
import test from "node:test";
import { setImmediate } from "node:timers/promises";

test("an older response cannot replace the latest save", async () => {
  // Given: a page with a pending body from its first reload.
  let events;
  globalThis.location = { pathname: "/chapter.md" };
  globalThis.EventSource = class extends EventTarget {
    constructor(url) {
      super();
      assert.equal(url, "/events?/chapter.md");
      events = this;
    }
  };
  const shown = [];
  globalThis.document = { body: { replaceWith: body => shown.push(body) } };
  globalThis.window = { scrollY: 24, scrollTo() {} };
  globalThis.DOMParser = class {
    parseFromString(text) { return { title: text, body: text }; }
  };
  let finishFirst;
  const first = new Promise(resolve => { finishFirst = resolve; });
  const bodies = [first, Promise.resolve("latest")];
  globalThis.fetch = async () => ({ ok: true, text: () => bodies.shift() });
  await import("../src/live.js");
  events.dispatchEvent(new Event("message"));
  await setImmediate();

  // When: the second save finishes first.
  events.dispatchEvent(new Event("message"));
  await setImmediate();
  assert.deepEqual(shown, ["latest"]);
  finishFirst("earlier");
  await setImmediate();

  // Then: the page and its title still show the latest save.
  assert.deepEqual(shown, ["latest"]);
  assert.equal(document.title, "latest");
});
