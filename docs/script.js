"use strict";

// A cover gives its colour to the page.
const colour = () => {
  const chosen = document.querySelector(".wall input:checked");
  if (chosen) document.documentElement.style.setProperty("--h", chosen.value);
};
document.querySelector(".wall").addEventListener("change", colour);
// A browser may remember another choice from the last visit.
colour();

// The screens of the app.
const VIEWS = {
  home: "Home: the albums played last, then the albums added last, with the player floating over the covers",
  album: "An album while it plays: its cover, its tracks, and the queue in a pane at the right",
  search: "Search results for “night”: an album and six tracks",
  tracks: "The table of all tracks, with the menu of one of them open",
};
const views = document.querySelector(".views");
const shown = document.getElementById("view");
const light = document.getElementById("light");
views.hidden = false;
views.addEventListener("click", (event) => {
  const button = event.target.closest("button");
  if (!button) return;
  for (const other of views.querySelectorAll("button")) {
    other.setAttribute("aria-pressed", String(other === button));
  }
  const view = button.dataset.view;
  // Only Home was pictured in the light theme.
  light.srcset = view === "home" ? "images/home-light.webp" : `images/${view}.webp`;
  shown.src = `images/${view}.webp`;
  shown.alt = VIEWS[view];
});

// The files of the latest release, straight from GitHub. Without an answer the links keep
// leading to the releases page.
const files = document.querySelectorAll("[data-file]");
fetch("https://api.github.com/repos/LilVoxa/RustMusic/releases?per_page=10")
  .then(async (answer) => {
    if (!answer.ok) return;
    const release = (await answer.json()).find((one) => !one.draft && !one.prerelease);
    const text = document.getElementById("release");
    if (!release) {
      const source = document.createElement("a");
      source.href = "#source";
      source.textContent = "build it yourself";
      text.replaceChildren("The first release is not out yet. It will come for the systems below. Until then, you can ", source, ".");
      for (const file of files) file.removeAttribute("href");
      return;
    }
    for (const file of files) {
      const asset = release.assets.find(({ name }) => name.endsWith(file.dataset.file));
      if (!asset) continue;
      file.href = asset.browser_download_url;
      const size = `${Math.round(asset.size / 1e6)} MB`;
      file.querySelector("span").append(` · ${size}`);
    }
    text.prepend(`Version ${release.tag_name}. `);
  })
  .catch(() => {});
