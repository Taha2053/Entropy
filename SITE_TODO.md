# Website: unverified facts and open decisions

Everything below is either not verifiable from the repository or conflicts with the brief. The site copy avoids these claims until resolved.

## Conflicts between brief and repository

| Topic | Brief | Repository | Site uses |
|---|---|---|---|
| Wedges per wheel | 6 | `MAX_WEDGES = 10`; real wheels have 4–9 items (`capabilities.rs`) | Real item lists per file type |
| Accent colour | `#3b6cff` | `#3157D5` in `crates/entropy-app/src/wheel.rs` | `#3b6cff` (brief) |
| Windows status | "in development" | "deferred to future milestones" in `docs/LIMITATIONS.md` | "not available" |
| File actions | includes "Inspect" | removed in commit `d950c29` | Share, Float Shelf, Copy, Move, Copy Path, Terminal, Rename, Duplicate |

## Performance budget miss

- Landing JS is about 180 kB gzipped against a 150 kB budget. Nearly all of it is the React 19 and Next 16 runtime; site code is a small share. Meeting the budget means leaving Next (for example plain static HTML plus a small script for the demo). Lighthouse is still 96–100 in every category with LCP about 1.1 s.

## Facts not verifiable from the repository

- **Release download.** README names `Entropy-x86_64.AppImage`, but no release URL exists. The site links no download.
- **Domain.** `SITE.url` is the placeholder `https://entropy.vercel.app`. Set the real domain before deploy (it feeds canonical URL, sitemap, OG, JSON-LD).
- **Version.** `SITE.version` is `0.1.0-dev`, a placeholder.
- **Waitlist endpoint.** `WAITLIST_ENDPOINT` is not set anywhere. The form shows "not connected yet" until it is.
- **Bluetooth transfer.** README says unverified. "Share" appears in the demo wheel only as an item; nothing claims it works.
- **Demo wheel placement.** The demo keeps the wheel inside the mock window. Whether the app repositions near screen edges is unverified; the site does not claim it.
- **Demo outputs for multi-file tools.** Extract Audio, Extract Frames, Rotate Pages, Split and Merge produce no file in the demo, because their real output names or extensions are not a single `<stem>_<suffix>.<ext>`.
- **Other distributions.** Marked "untested".

## Licensing questions

- Bundled engines (FFmpeg, FFprobe, QPDF, Ghostscript, jpegtran, libheif, bsdtar, LibreOffice per README) keep their own licences. Obligations need review before a public release. The site only says engines "keep their own licenses".

## Content decisions

- **Tangerine.** Not mentioned anywhere on the site.
- **macOS.** Not mentioned anywhere on the site.
- **No stats, testimonials, logos, or download counts.**

## Deployment notes

- Vercel project Root Directory must be `website`.
- `vercel.json` sets `framework: null` and `outputDirectory: out` so `api/waitlist.ts` deploys as an Edge Function beside the static export. Not yet exercised on Vercel.
- CSP: `scripts/csp.mjs` runs after `next build`, hashes every inline script and injects a `<meta>` CSP per page. The `vercel.json` header policy allows inline script only so the meta policy can narrow it to those hashes; the header also carries `frame-ancestors 'none'`, which meta cannot set. Verified locally with the real headers: no CSP violations, page hydrates.
- Waitlist rate limit: 5 requests per 10 minutes per client IP, held in memory per Edge instance. Best-effort only; a distributed flood needs Vercel firewall rules or a shared store.
- HSTS is set without `preload`. Add `preload` only once the final domain is decided.
- Env vars: `WAITLIST_ENDPOINT` (server), `NEXT_PUBLIC_WAITLIST_ENABLED=true` (build time) to show the form.
