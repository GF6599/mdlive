// Served at /live.js. The page policy runs no other script.
const events = new EventSource("/events?" + location.pathname);

events.addEventListener("message", async () => {
  const response = await fetch(location.pathname, { cache: "no-store" });
  if (!response.ok) {
    return;
  }
  const page = new DOMParser().parseFromString(await response.text(), "text/html");
  const top = window.scrollY;
  document.title = page.title;
  document.body.replaceWith(page.body);
  window.scrollTo(0, top);
});
