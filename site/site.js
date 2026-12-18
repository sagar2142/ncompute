// The website's only script.

// The menu of small screens: it closes after a choice, on Escape, on a tap outside it,
// and when the screen gets wide enough for the links in the top bar.
{
  const menu = document.querySelector("details.menu");
  if (menu) {
    const close = () => { menu.open = false; };
    menu.addEventListener("click", (e) => { if (e.target.closest("nav a")) close(); });
    document.addEventListener("click", (e) => { if (menu.open && !menu.contains(e.target)) close(); });
    document.addEventListener("keydown", (e) => {
      if (e.key === "Escape" && menu.open) { close(); menu.querySelector("summary").focus(); }
    });
    matchMedia("(min-width: 900px)").addEventListener("change", (q) => { if (q.matches) close(); });
  }
}

// Safari (every browser on iPhone and iPad, and Safari on a Mac) plays a video only from a server
// that sends it in parts, which Cloudflare Pages does not. So Safari gets the same video as small
// streaming pieces (video/hls), and the other browsers keep the single MP4 file.
{
  const video = document.querySelector("video[data-hls]");
  if (video && /Apple/.test(navigator.vendor) && video.canPlayType("application/vnd.apple.mpegurl")) {
    video.src = video.dataset.hls;
  }
  // A big play button, so the poster doesn't look like a still picture. Gone once it plays.
  const big = document.querySelector(".bigplay");
  if (video && big) {
    big.hidden = false;
    big.addEventListener("click", () => { video.play().catch(() => {}); });
    video.addEventListener("play", () => { big.hidden = true; }, { once: true });
  }
}
