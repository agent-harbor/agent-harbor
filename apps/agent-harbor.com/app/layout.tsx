/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import type { Metadata } from 'next';
import { Space_Grotesk, Inter, Manrope } from 'next/font/google';
import './globals.css';
import { siteName, siteUrl, opengraphImageUrl, xUrl } from './lib/constants';

const spaceGrotesk = Space_Grotesk({
  subsets: ['latin'],
  variable: '--font-space-grotesk',
  display: 'swap',
});

const inter = Inter({
  subsets: ['latin'],
  variable: '--font-inter',
  display: 'swap',
});

const manrope = Manrope({
  subsets: ['latin'],
  variable: '--font-manrope',
  display: 'swap',
});

export const metadata: Metadata = {
  title: `${siteName} - The Kinetic Observatory`,
  description:
    'Deploy, observe, and debug complex engineering workflows in a sandboxed environment 10x more performant than git worktrees.',
  openGraph: {
    url: siteUrl,
    images: [
      {
        url: opengraphImageUrl,
        width: 1200,
        height: 630,
        secureUrl: opengraphImageUrl,
        alt: siteName,
      },
    ],
    type: 'website',
    siteName,
  },
  twitter: {
    site: xUrl,
    images: [opengraphImageUrl],
  },
};

export default function RootLayout({
  children,
}: Readonly<{
  children: React.ReactNode;
}>) {
  return (
    <html
      lang="en"
      className={`dark ${spaceGrotesk.variable} ${inter.variable} ${manrope.variable}`}
    >
      <head>
        <link
          href="https://fonts.googleapis.com/css2?family=Material+Symbols+Outlined:wght,FILL@100..700,0..1&display=swap"
          rel="stylesheet"
        />
      </head>
      <body className="selection:bg-primary selection:text-on-primary">{children}</body>
    </html>
  );
}
