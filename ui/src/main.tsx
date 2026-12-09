import { createRoot } from "react-dom/client";
import { App } from "./App";
import { StoreProvider } from "./store";
import "./styles.css";

// On macOS the desktop window has no title bar: the window buttons sit over
// the toolbar, which leaves room for them and drags the window.
// In full screen macOS hides those buttons, so the room goes too. Ask the
// window itself: comparing against the screen size fails on displays with a
// notch, where a full-screen window is shorter than the screen.
if (window.__TAURI__ && /Mac/.test(navigator.userAgent)) {
  const root = document.documentElement;
  const win = window.__TAURI__.window.getCurrentWindow();
  const update = () =>
    win
      .isFullscreen()
      .then((full) => root.classList.toggle("mac-window", !full))
      .catch(() => root.classList.add("mac-window"));
  root.classList.add("mac-window");
  update();
  window.addEventListener("resize", update);
}
createRoot(document.getElementById("root")!).render(
  <StoreProvider>
    <App />
  </StoreProvider>,
);
