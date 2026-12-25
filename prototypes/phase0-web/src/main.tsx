import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import "@bixlab/mtone/styles.css";
import "uplot/dist/uPlot.min.css";
import "./index.css";
import App from "./App";

createRoot(document.getElementById("root")!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
