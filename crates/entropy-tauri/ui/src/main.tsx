import { createRoot } from "react-dom/client";
import { installChromeGuards } from "@/lib/platform";
import { App } from "./App";
import "./styles/app.css";

installChromeGuards();
createRoot(document.getElementById("root")!).render(<App />);
