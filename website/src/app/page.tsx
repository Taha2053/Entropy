import type { Metadata } from "next";
import { SITE } from "@/config";
import { RadialDemo } from "@/components/demo/RadialDemo";
import { ThemeToggle } from "@/components/ThemeToggle";
import { WaitlistForm } from "@/components/WaitlistForm";

export const metadata: Metadata = { alternates: { canonical: "/" } };

/** Convert targets and tools from crates/entropy-core/src/capabilities.rs. */
const FORMATS = [
  ["Images", "To WebP, JPG, PNG, HEIC, TIFF, AVIF, BMP, PDF. Compress, resize, crop, rotate, strip metadata."],
  ["Video", "To MP4, MOV, MKV, WebM, AVI, WMV, GIF, MP3. Compress, trim, extract audio, mute, extract frames."],
  ["Audio", "To MP3, M4A, WAV, FLAC, OGG, Opus, AIFF, WMA. Compress, trim, change bitrate, strip metadata."],
  ["PDF", "To DOCX, Pages, PPTX, XLSX, JPG, PNG, EPUB, TXT, Markdown. Organize, compress, rotate pages, split, merge."],
  ["Documents", "To DOCX, Pages, Markdown, TXT, EPUB, HTML, PDF."],
  ["Slides", "To PDF, JPG, PNG."],
  ["Spreadsheets", "To XLSX, ODS, CSV, TSV, PDF."],
  ["Subtitles", "To SRT, VTT, TXT."],
  ["Archives", "To ZIP, TAR, GZIP. Extract and inspect. Folders can be archived."],
];

const FAQ = [
  ["Does anything leave my machine?", "No. Entropy has no telemetry, analytics, account, or cloud fallback. Processing engines come from the installation bundle only."],
  ["Are my original files changed?", "No. Output is staged beside the destination, checked, then published without overwriting an existing file."],
  ["Which systems are supported?", "Ubuntu 24.04 LTS on x86_64, with GTK 4.14+ and libadwaita 1.5+ from the host. Other distributions are untested."],
  ["Does it work on Wayland?", "Global triggers need X11. On Wayland the tray, file-manager menu entries, and in-app actions remain."],
  ["Is it free?", "Entropy is licensed under AGPL-3.0-or-later. Bundled engines keep their own licenses, listed in the repository."],
];

export default function Home() {
  return (
    <>
      <header className="mx-auto flex max-w-[1120px] items-center justify-between gap-4 px-5 py-5">
        <a href="/" className="font-mono text-sm tracking-wide">entropy</a>
        <nav aria-label="Primary" className="flex items-center gap-4 text-sm text-[var(--muted)] sm:gap-5">
          <a href="#formats" className="hidden hover:text-[var(--text)] sm:inline">Formats</a>
          <a href="#privacy" className="hidden hover:text-[var(--text)] sm:inline">Privacy</a>
          <a href="#faq" className="hidden hover:text-[var(--text)] sm:inline">FAQ</a>
          <a href={SITE.repoUrl} className="hover:text-[var(--text)]">Source</a>
          <ThemeToggle />
        </nav>
      </header>

      <main id="main" className="mx-auto max-w-[1120px] px-5">
        <section className="grid gap-8 pb-16 pt-10 md:grid-cols-12 md:pt-16">
          <div className="md:col-span-6">
            <p className="font-mono text-xs uppercase tracking-widest text-[var(--muted)]">Linux · offline · {SITE.version}</p>
            <h1 className="mt-4 text-4xl font-semibold leading-tight md:text-5xl">
              Convert files from a radial wheel. Nothing leaves your machine.
            </h1>
            <p className="mt-5 max-w-prose text-lg text-[var(--muted)]">{SITE.tagline}</p>
            <div className="mt-8 flex flex-wrap items-center gap-3 text-sm text-[var(--muted)]">
              <span>Select files, hold</span>
              <span className="keycap">Shift</span>
              <span className="keycap">Ctrl</span>
              <span className="keycap">Alt</span>
              <span>to pick a category.</span>
            </div>
          </div>
          <div className="md:col-span-6">
            <RadialDemo />
          </div>
        </section>

        <section id="formats" aria-labelledby="formats-heading" className="border-t border-[var(--line)] py-16">
          <h2 id="formats-heading" className="text-2xl font-semibold">Formats</h2>
          <dl className="mt-8 grid gap-px overflow-hidden rounded-lg border border-[var(--line)] bg-[var(--line)] md:grid-cols-2">
            {FORMATS.map(([kind, text]) => (
              <div key={kind} className="bg-[var(--surface)] p-5">
                <dt className="font-mono text-sm">{kind}</dt>
                <dd className="mt-1 text-sm text-[var(--muted)]">{text}</dd>
              </div>
            ))}
          </dl>
          <p className="mt-4 text-sm text-[var(--muted)]">The wheel only offers what the selected file supports. Results are written beside the original.</p>
        </section>

        <section id="privacy" aria-labelledby="privacy-heading" className="border-t border-[var(--line)] py-16">
          <h2 id="privacy-heading" className="text-2xl font-semibold">Privacy by construction</h2>
          <ul className="mt-6 grid gap-4 md:grid-cols-3">
            <li className="rounded-lg border border-[var(--line)] bg-[var(--surface)] p-5 text-sm">
              <p className="font-medium">No network</p>
              <p className="mt-2 text-[var(--muted)]">No telemetry, analytics, accounts, uploads, or runtime downloads.</p>
            </li>
            <li className="rounded-lg border border-[var(--line)] bg-[var(--surface)] p-5 text-sm">
              <p className="font-medium">Originals are kept</p>
              <p className="mt-2 text-[var(--muted)]">Results are written beside the source and published without replacing an existing file.</p>
            </li>
            <li className="rounded-lg border border-[var(--line)] bg-[var(--surface)] p-5 text-sm">
              <p className="font-medium">Engines are sandboxed</p>
              <p className="mt-2 text-[var(--muted)]">Engines run with a cleared environment, private temp directories, resource limits, and a seccomp filter that blocks IP sockets.</p>
            </li>
          </ul>
        </section>

        <section id="install" aria-labelledby="install-heading" className="border-t border-[var(--line)] py-16">
          <h2 id="install-heading" className="text-2xl font-semibold">Build from source</h2>
          <p className="mt-3 max-w-prose text-sm text-[var(--muted)]">
            Entropy is in active development. Packages are built from the repository; no prebuilt download is linked here yet.
          </p>
          <pre className="mt-6 overflow-x-auto rounded-lg border border-[var(--line)] bg-[var(--surface)] p-5 font-mono text-sm leading-relaxed"><code>{`git clone ${SITE.cloneUrl}
cd Entropy
cargo build --release --workspace
cargo test --workspace`}</code></pre>
          <p className="mt-4 text-sm text-[var(--muted)]">
            Requires Ubuntu 24.04 LTS on x86_64 with GTK 4.14+ and libadwaita 1.5+. Full setup and packaging steps are in the{" "}
            <a className="underline underline-offset-4" href={SITE.repoUrl}>README</a>.
          </p>
          <ul className="mt-6 divide-y divide-[var(--line)] rounded-lg border border-[var(--line)]">
            {SITE.platforms.map((p) => (
              <li key={p.name} className="flex items-center justify-between px-5 py-3 text-sm">
                <span>{p.name}</span>
                <span className={p.status === "supported" ? "text-[var(--done)]" : "text-[var(--muted)]"}>{p.status}</span>
              </li>
            ))}
          </ul>
        </section>

        <section id="waitlist" aria-labelledby="waitlist-heading" className="border-t border-[var(--line)] py-16">
          <h2 id="waitlist-heading" className="text-2xl font-semibold">Release notes</h2>
          <p className="mt-3 max-w-prose text-sm text-[var(--muted)]">
            Leave an address to hear about releases. It is used only for that and is not shared.
          </p>
          <div className="mt-6 max-w-md">
            <WaitlistForm enabled={SITE.waitlistEnabled} />
          </div>
        </section>

        <section id="faq" aria-labelledby="faq-heading" className="border-t border-[var(--line)] py-16">
          <h2 id="faq-heading" className="text-2xl font-semibold">Questions</h2>
          <dl className="mt-6 divide-y divide-[var(--line)]">
            {FAQ.map(([q, a]) => (
              <div key={q} className="py-4">
                <dt className="font-medium">{q}</dt>
                <dd className="mt-2 max-w-prose text-sm text-[var(--muted)]">{a}</dd>
              </div>
            ))}
          </dl>
        </section>
      </main>

      <footer className="mx-auto flex max-w-[1120px] flex-wrap justify-between gap-3 border-t border-[var(--line)] px-5 py-8 text-sm text-[var(--muted)]">
        <span>{SITE.name} {SITE.version} · {SITE.license}</span>
        <span className="flex gap-4">
          <a href={SITE.repoUrl} className="hover:text-[var(--text)]">Source</a>
          <a href={SITE.licenseUrl} className="hover:text-[var(--text)]">License</a>
        </span>
      </footer>

      <script
        type="application/ld+json"
        dangerouslySetInnerHTML={{
          __html: JSON.stringify({
            "@context": "https://schema.org",
            "@type": "SoftwareApplication",
            name: SITE.name,
            description: SITE.tagline,
            applicationCategory: "UtilitiesApplication",
            operatingSystem: "Linux",
            softwareVersion: SITE.version,
            license: SITE.licenseUrl,
            offers: { "@type": "Offer", price: "0", priceCurrency: "USD" },
            url: SITE.url,
          }),
        }}
      />
    </>
  );
}
