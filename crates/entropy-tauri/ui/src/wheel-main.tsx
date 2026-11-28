import { createRoot } from "react-dom/client";
import { WheelApp } from "./wheel";
import { wheelMetrics } from "./components/glass/GlassWheel";

wheelMetrics();

createRoot(document.getElementById("root")!).render(<WheelApp />);
