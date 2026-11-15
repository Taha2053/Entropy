import type { Metadata, Viewport } from "next";
import { Inter, JetBrains_Mono } from "next/font/google";
import type { ReactNode } from "react";
import { SITE } from "@/config";
import "./globals.css";

const inter = Inter({ subsets: ["latin"], variable: "--font-inter", display: "swap" });
const jetbrains = JetBrains_Mono({ subsets: ["latin"], variable: "--font-jetbrains", display: "swap" });

export const metadata: Metadata = {
  metadataBase: new URL(SITE.url),
  title: { default: "Entropy: offline file conversion for Linux", template: "%s | Entropy" },
  description:
    "Entropy converts, compresses and organises files on Linux from a radial wheel. Everything runs on your machine.",
  applicationName: "Entropy",
  icons: { icon: "/favicon.svg" },
  openGraph: {
    title: "Entropy: offline file conversion for Linux",
    description: "A radial wheel for converting and organising files. Everything runs locally.",
    url: SITE.url,
    siteName: "Entropy",
    images: [{ url: "/og.png", width: 1200, height: 630, alt: "Entropy radial wheel over a file manager" }],
    type: "website",
  },
  twitter: { card: "summary_large_image" },
};

export const viewport: Viewport = {
  themeColor: [
    { media: "(prefers-color-scheme: dark)", color: "#090c12" },
    { media: "(prefers-color-scheme: light)", color: "#f6f7f9" },
  ],
  width: "device-width",
  initialScale: 1,
};

export default function RootLayout({ children }: { children: ReactNode }) {
  return (
    <html lang="en" className={`${inter.variable} ${jetbrains.variable}`} suppressHydrationWarning>
      <head>
        {/* Blocking on purpose: sets data-theme before paint. External so CSP stays free of inline script. */}
        {/* eslint-disable-next-line @next/next/no-sync-scripts */}
        <script src="/theme.js" />
      </head>
      <body>
        <a
          href="#main"
          className="sr-only focus:not-sr-only focus:absolute focus:left-4 focus:top-4 focus:rounded focus:bg-[var(--surface)] focus:px-3 focus:py-2"
        >
          Skip to content
        </a>
        {children}
      </body>
    </html>
  );
}
