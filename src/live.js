// Served at /live.js. The page policy runs no other script.
const events = new EventSource("/events?" + location.pathname);

let latestSave = 0;
events.addEventListener("message", async () => {
  const save = ++latestSave;
  const response = await fetch(location.pathname, { cache: "no-store" });
  if (!response.ok) {
    return;
  }
  const text = await response.text();
  if (save !== latestSave) return;
  const page = new DOMParser().parseFromString(text, "text/html");
  const top = window.scrollY;
  document.title = page.title;
  document.body.replaceWith(page.body);
  window.scrollTo(0, top);
});
