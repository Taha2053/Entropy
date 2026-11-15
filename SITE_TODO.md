# Website: unverified facts and open decisions

Everything below is either not verifiable from the repository or conflicts with the brief. The site copy avoids these claims until resolved.

## Conflicts between brief and repository

| Topic | Brief | Repository | Site uses |
|---|---|---|---|
| Wedges per wheel | 6 | `MAX_WEDGES = 10` in `crates/entropy-app/src/wheel.rs` | 6 in the demo only |
| Accent colour | `#3b6cff` | `#3157D5` in `wheel.rs` | `#3b6cff` (brief) |
| Windows status | "in development" | "deferred to future milestones" in `docs/LIMITATIONS.md` | "not available" |
| File actions | includes "Inspect" | removed in commit `d950c29` ("Remove Inspect and Find Duplicates from file actions wheel") | not shown as file action |

## Facts not verifiable from the repository

- **Release download.** README points to `Entropy-x86_64.AppImage`, but no release URL is in the repo. The site does not link a download.
- **Vercel project name and domain.** `SITE.url` is `https://entropy.vercel.app` as a placeholder. Set the real domain before deploy.
- **Waitlist endpoint.** `WAITLIST_ENDPOINT` is not set anywhere. Form shows "not connected yet" until the operator sets it.
- **Bluetooth transfer.** README says it is unverified. Not mentioned as working.
- **Audio AAC vs M4A.** README lists AAC; `capabilities.rs` lists M4A. Page says AAC per README; confirm.
- **Wheel labels for images.** Demo mirrors `capabilities.rs` (WebP, JPG, PNG, AVIF, BMP, PDF). The live app may differ by file kind.
- **Tested environment.** KDE Plasma 5.27.11 X11 is "observed on the dev host" in `docs/DESKTOP_INTEGRATION.md`. Not claimed as a supported desktop.
- **Other distributions.** Marked "untested". No claim either way.

## Licensing questions

- Bundled engines (FFmpeg, LibreOffice or others per `docs/DEPENDENCIES.md`) keep their own licences. Exact list and obligations need review before publishing a release. The site only says engines "keep their own licenses".
- No statement on whether the AppImage bundle is redistributable beyond AGPL terms.

## Content decisions

- **Tangerine.** Not mentioned. The name does not appear in any repo source file. Nothing about affiliation is claimed. Neutral "inspired by radial menus" line in FAQ can be removed if you prefer.
- **No macOS mention** on the page, per brief. Platform table lists it as not available.
- **No stats, testimonials, logos, or download counts.**

## Deployment notes

- The site lives in `website/`. Vercel project root must be set to `website` (or deploy with `vercel --cwd website`).
- `vercel.json` sets `framework: null` so the root `api/waitlist.ts` Edge Function is deployed. Next's static export does not include route handlers.
- Local `next start`/static preview has no `/api/waitlist`; the form shows a network error there. Expected.
- CSP is `script-src 'self'`. Next's static output may need inline bootstrap scripts; verify in browser console after deploy. If it blocks, add hashes, do not add `unsafe-inline`.
- Vercel Edge Function: needs `WAITLIST_ENDPOINT` and `NEXT_PUBLIC_WAITLIST_ENABLED=true` env vars to go live.

## Verification status

See the final report. Items not run are listed there, not here.
