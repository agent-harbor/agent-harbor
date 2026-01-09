/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { Layout, Navbar } from 'nextra-theme-docs';
import { Head } from 'nextra/components';
import { getPageMap } from 'nextra/page-map';
import { ReactNode } from 'react';
import { Metadata } from 'next';
import { Manrope } from 'next/font/google';

import './globals.css';
import { Logo } from '../components/Logo';
import {
  siteName,
  siteUrl,
  opengraphImageUrl,
  xUrl,
  docsRepositoryBase,
  projectLink,
} from '../lib/constants';

const manrope = Manrope({
  subsets: ['latin'],
});

export const metadata: Metadata = {
  title: siteName,
  description:
    'Documentation for Agent Harbor - A powerful YOLO-mode harness for long-horizon vibe engineering, enabling local orchestration of Claude, Gemini, and Codex with advanced sandboxing and instant rollbacks.',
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

const navbar = <Navbar logo={<Logo />} projectLink={projectLink} />;

type RootLayoutProps = {
  children: ReactNode;
};

const LastUpdated = () => <span />;

export default async function RootLayout({ children }: RootLayoutProps) {
  return (
    <html lang="en" dir="ltr" suppressHydrationWarning className={manrope.className}>
      <Head />
      <body>
        <Layout
          navbar={navbar}
          pageMap={await getPageMap()}
          docsRepositoryBase={docsRepositoryBase}
          lastUpdated={<LastUpdated />}
        >
          {children}
        </Layout>
      </body>
    </html>
  );
}
