import { createRoot } from "react-dom/client";
import { installChromeGuards } from "@/lib/platform";
import { WheelApp } from "./wheel";
import { wheelMetrics } from "./components/glass/GlassWheel";

wheelMetrics();

installChromeGuards();
createRoot(document.getElementById("root")!).render(<WheelApp />);
