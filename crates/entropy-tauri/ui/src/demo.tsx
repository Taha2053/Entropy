import { useLayoutEffect, useRef, useState } from "react";
import { Moon, PanelTop, Plus, Sun } from "lucide-react";
import { createRoot } from "react-dom/client";
import {
  Button, ColorPicker, ColorWell, ConfirmPopover, IconButton, Input, KeyBadge, NumberField, PageScroll,
  PathField, Popover, ProgressBar, Segmented, Select, SettingsGroup, SettingsRow, Slider, StatusChip, Switch,
  TextField, TitleBar, Toast, ToastStack, Tooltip, WindowFrame, type ToastProps,
} from "@/components/ui";
import { applyAccent, DEFAULT_ACCENT } from "@/lib/accent";
import { installChromeGuards } from "@/lib/platform";
import "./styles/app.css";
import "./styles/preferences.css";

const modes = [
  { value: "light", label: "Light", icon: <Sun /> },
  { value: "dark", label: "Dark", icon: <Moon /> },
] as const;
const fonts = [{ value: "sans", label: "Inter" }, { value: "mono", label: "DM Mono" }] as const;
const options = [
  { value: "fast", label: "Fast" }, { value: "balanced", label: "Balanced" }, { value: "max", label: "Maximum", disabled: true },
] as const;
const folder = "/home/entropy/Pictures/Projects/Print-ready/Product Photography/Exports";
const notifications = ["info", "success", "error", "progress"] as const;

function Demo() {
  const [theme, setTheme] = useState<"light" | "dark">(() => matchMedia("(prefers-color-scheme: dark)").matches ? "dark" : "light");
  const [font, setFont] = useState<"sans" | "mono">("sans");
  const [accent, setAccent] = useState(DEFAULT_ACCENT);
  const [preset, setPreset] = useState<"fast" | "balanced" | "max">("balanced");
  const [on, setOn] = useState(true);
  const [number, setNumber] = useState(320);
  const [percent, setPercent] = useState(80);
  const [path, setPath] = useState("");
  const [menu, setMenu] = useState(false);
  const [toast, setToast] = useState<ToastProps["variant"]>();
  const anchor = useRef<HTMLButtonElement>(null);

  useLayoutEffect(() => {
    document.documentElement.dataset.theme = theme;
    document.documentElement.dataset.bodyFont = font;
    applyAccent(accent);
  }, [theme, font, accent]);

  return <WindowFrame>
    <TitleBar title="UI components" icon={<PanelTop />} actions={
      <Segmented aria-label="Appearance theme" value={theme} options={modes} onChange={setTheme} />
    } />
    <PageScroll style={{ padding: "var(--content-padding-top) var(--content-padding-x)" }}>
      <SettingsGroup title="Appearance">
        <SettingsRow label="Body font" control={<Segmented aria-label="Body font" value={font} options={fonts} onChange={setFont} />} />
        <SettingsRow label="Accent" control={<ColorWell presets value={accent} onChange={setAccent} />} />
        <SettingsRow label="Disabled / invalid colour">
          <ColorWell disabled value={accent} onChange={setAccent} />
          <ColorWell value={accent} onChange={setAccent} error="Choose a colour with more contrast." />
        </SettingsRow>
        <SettingsRow label="Picker" control={<ColorPicker value={accent} onChange={setAccent} />} />
        <SettingsRow label="Disabled picker" control={<ColorPicker disabled value={accent} onChange={setAccent} />} />
      </SettingsGroup>
      <SettingsGroup title="Actions and choices">
        <SettingsRow label="Buttons">
          <Button variant="primary" size="lg" icon={<Plus />} onClick={() => setToast("success")}>Add file</Button>
          <Button size="sm" onClick={() => setToast("info")}>Secondary</Button>
          <Button variant="destructive" onClick={() => setToast("error")}>Remove</Button>
          <Button variant="ghost" onClick={() => setToast("info")}>Ghost</Button>
          <IconButton label="Add file" icon={<Plus />} onClick={() => setToast("success")} />
        </SettingsRow>
        <SettingsRow label="Disabled / invalid buttons">
          <Button variant="primary" disabled>Disabled</Button>
          <Button aria-invalid="true" onClick={() => setToast("error")}>Invalid</Button>
          <IconButton label="Unavailable" icon={<Plus />} disabled />
        </SettingsRow>
        <SettingsRow label="Switches">
          <Switch aria-label="Demo switch" checked={on} onChange={setOn} />
          <Switch aria-label="Disabled switch" disabled checked={on} onChange={setOn} />
          <Switch aria-label="Invalid switch" aria-invalid checked={!on} onChange={(next) => setOn(!next)} />
        </SettingsRow>
        <SettingsRow label="Select">
          <Select aria-label="Quality" value={preset} options={options} onChange={setPreset} />
          <Select aria-label="Unavailable quality" disabled value={preset} options={options} onChange={setPreset} />
          <Select aria-label="Invalid quality" aria-invalid value={preset} options={options} onChange={setPreset} />
        </SettingsRow>
        <SettingsRow label="Segmented">
          <Segmented aria-label="Quality segments" value={preset} options={options} onChange={setPreset} />
          <Segmented aria-label="Unavailable font" disabled value={font} options={fonts} onChange={setFont} />
          <Segmented aria-label="Invalid font" aria-invalid value={font} options={fonts} onChange={setFont} />
        </SettingsRow>
      </SettingsGroup>
      <SettingsGroup title="Fields">
        <SettingsRow label="Text" hint="Fields and error messages remain selectable.">
          <TextField aria-label="Name" placeholder="File name" />
          <TextField aria-label="Disabled name" defaultValue="Untitled" disabled />
          <TextField aria-label="Invalid name" defaultValue="/" error="A file name cannot contain a slash." />
          <Input aria-label="Basic input" placeholder="Basic input" />
          <Input aria-label="Disabled basic input" value="Untitled" disabled />
          <Input aria-label="Invalid basic input" aria-invalid="true" defaultValue="/" />
        </SettingsRow>
        <SettingsRow label="Stepper">
          <NumberField aria-label="Width" min={240} max={440} step={10} unit="px" value={number} onCommit={setNumber} />
          <NumberField aria-label="Disabled width" disabled unit="px" value={number} onCommit={setNumber} />
          <NumberField aria-label="Invalid width" unit="px" value={number} onCommit={setNumber} error="This width is unavailable." />
        </SettingsRow>
        <SettingsRow label="Slider">
          <Slider aria-label="Invalid opacity" min={65} max={100} unit="%" value={percent} onChange={setPercent} error="This opacity is unavailable." />
          <Slider aria-label="Opacity" min={65} max={100} unit="%" value={percent} onChange={setPercent} />
          <Slider aria-label="Disabled opacity" disabled min={65} max={100} unit="%" value={percent} onChange={setPercent} />
        </SettingsRow>
        <SettingsRow label="Path">
          <PathField aria-label="Output folder" value={path} onBrowse={() => setPath(path ? "" : folder)} />
          <PathField aria-label="Disabled path" value={folder} disabled onBrowse={() => setPath(folder)} />
          <PathField aria-label="Invalid path" value={folder} onBrowse={() => setPath(folder)} error="The destination is unavailable." />
        </SettingsRow>
      </SettingsGroup>
      <SettingsGroup title="Overlays and feedback">
        <SettingsRow label="Overlays">
          <Tooltip label="A keyboard and pointer tooltip"><Button onClick={() => setToast("info")}>Tooltip</Button></Tooltip>
          <Button ref={anchor} aria-expanded={menu} onClick={() => setMenu(!menu)}>Popover</Button>
          <Popover anchorRef={anchor} open={menu} role="dialog" aria-label="Example popover" autoFocus onClose={() => setMenu(false)}>
            <Button onClick={() => { setMenu(false); anchor.current?.focus(); }}>Close popover</Button>
          </Popover>
          <ConfirmPopover trigger={<Button>Reset</Button>} title="Reset accent?" body="This restores royal blue." confirmLabel="Reset" destructive
            onConfirm={() => { setAccent(DEFAULT_ACCENT); setToast("success"); }} />
          <ConfirmPopover disabled trigger={<Button>Disabled confirm</Button>} title="Unavailable" body="No changes to reset." onConfirm={() => setAccent(DEFAULT_ACCENT)} />
        </SettingsRow>
        <SettingsRow label="Key badges">
          <KeyBadge>Ctrl</KeyBadge><KeyBadge large>Shift</KeyBadge>
          <Button variant="primary" onClick={() => setToast("info")}><KeyBadge onAccent>Alt</KeyBadge></Button>
        </SettingsRow>
        <SettingsRow label="Statuses">
          {(["queued", "running", "completed", "failed", "cancelled"] as const).map((status) => <StatusChip key={status} status={status} />)}
        </SettingsRow>
        <SettingsRow label="Progress">
          <div style={{ inlineSize: "var(--slider-width)", maxInlineSize: "100%" }}><ProgressBar value={percent / 100} /></div>
          <div style={{ inlineSize: "var(--slider-width)", maxInlineSize: "100%" }}><ProgressBar /></div>
        </SettingsRow>
        <SettingsRow label="Notifications">
          {notifications.map((variant) => <Button key={variant} onClick={() => setToast(variant)}>{variant}</Button>)}
        </SettingsRow>
      </SettingsGroup>
    </PageScroll>
    <ToastStack>{toast && <Toast key={toast} title={toast === "error" ? "Could not complete action" : "Example notification"} variant={toast}
      body="The component gallery sent this notification." progress={percent / 100} onClose={() => setToast(undefined)} />}</ToastStack>
  </WindowFrame>;
}

installChromeGuards();
createRoot(document.getElementById("root")!).render(<Demo />);
