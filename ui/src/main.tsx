import { createRoot } from "react-dom/client";
import { App } from "./App";
import { StoreProvider } from "./store";
import "./styles.css";

// On macOS the desktop window has no title bar: the window buttons sit over
// the toolbar, which leaves room for them and drags the window. The desktop
// shell removes the room in full screen (see window_buttons in main.rs).
if (window.__TAURI__ && /Mac/.test(navigator.userAgent))
  document.documentElement.classList.add("mac-window");
createRoot(document.getElementById("root")!).render(
  <StoreProvider>
    <App />
  </StoreProvider>,
);
