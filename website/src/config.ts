// Single source for facts shown on the site. Each value that is not verified
// against the repo is listed in SITE_TODO.md at the repository root.

export const SITE = {
  name: "Entropy",
  tagline: "Offline file conversion for Linux, driven by a radial wheel.",
  url: "https://entropy.vercel.app",
  repoUrl: "https://github.com/Taha2053/Entropy",
  cloneUrl: "https://github.com/Taha2053/Entropy.git",
  license: "AGPL-3.0-or-later",
  licenseUrl: "https://github.com/Taha2053/Entropy/blob/main/LICENSE",
  /** Version string shown on the page; read from Cargo.toml at release time. */
  version: "0.1.0-dev",
  /** Platform status, sourced from README.md and docs/LIMITATIONS.md. */
  platforms: [
    { name: "Ubuntu 24.04 LTS, x86_64", status: "supported" },
    { name: "Other Linux distributions", status: "untested" },
    { name: "Windows", status: "not available" },
    { name: "macOS", status: "not available" },
  ],
  /** Waitlist is off until an endpoint is configured by the operator. */
  waitlistEnabled: process.env.NEXT_PUBLIC_WAITLIST_ENABLED === "true",
} as const;
