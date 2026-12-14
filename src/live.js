// Served at /live.js. The page policy runs no other script.
const events = new EventSource("/events?" + location.pathname);

let latestSave = 0;
let shown = null;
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
  const open = shown?.source;
  shown = null;
  document.title = page.title;
  document.body.replaceWith(page.body);
  window.scrollTo(0, top);
  if (open) {
    const again = [...document.body.querySelectorAll("img")].find(picture => picture.src === open);
    if (again) show(again);
  }
});

// The text column is too narrow to read a screenshot or a large diagram, so a click shows the
// picture over the page at the size of the window. A picture inside a link follows the link.
document.addEventListener("click", event => {
  const picture = event.target.closest("img");
  if (picture && !picture.closest("a, dialog")) show(picture);
});

function show(picture) {
  const view = document.createElement("dialog");
  view.className = "picture-view";
  const close = document.createElement("button");
  close.textContent = "✕ Esc";
  close.addEventListener("click", () => view.close());
  const stage = document.createElement("div");
  stage.className = "stage";
  const large = document.createElement("img");
  large.src = picture.src;
  large.alt = picture.alt;
  large.addEventListener("click", () => view.classList.toggle("actual"));
  stage.append(large);
  const caption = document.createElement("p");
  caption.textContent = picture.alt;
  view.append(close, stage, caption);
  view.addEventListener("click", event => {
    if (event.target === view || event.target === stage) view.close();
  });
  view.addEventListener("close", () => {
    view.remove();
    if (shown?.view === view) shown = null;
  });
  document.body.append(view);
  view.showModal();
  shown = { view, source: picture.src };
}
