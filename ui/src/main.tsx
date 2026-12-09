import { createRoot } from "react-dom/client";
import { App } from "./App";
import { StoreProvider } from "./store";
import "./styles.css";

// On macOS the desktop window has no title bar: the window buttons sit over
// the toolbar, which leaves room for them and drags the window.
// In full screen macOS hides those buttons, so the room goes too.
if ("__TAURI_INTERNALS__" in window && /Mac/.test(navigator.userAgent)) {
  const root = document.documentElement;
  const update = () =>
    root.classList.toggle(
      "mac-window",
      !(
        window.innerWidth === screen.width &&
        window.innerHeight === screen.height
      ),
    );
  update();
  window.addEventListener("resize", update);
}
createRoot(document.getElementById("root")!).render(
  <StoreProvider>
    <App />
  </StoreProvider>,
);
