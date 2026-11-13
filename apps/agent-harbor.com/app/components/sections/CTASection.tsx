/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import InstallCommand from '../ui/InstallCommand';
import {
  docsUrl,
  installDocsUrl,
  linuxPortableUrl,
  loginUrl,
  macosDmgUrl,
} from '../../lib/constants';

/**
 * Closing call to action.
 *
 * Agent Harbor is released, so this section points at the install script and the
 * downloads rather than collecting waitlist signups. The section id is `install`
 * and the navbar's Install button scrolls to it — keep the two in sync.
 */
export default function CTASection() {
  return (
    <section
      id="install"
      className="max-w-5xl mx-auto px-8 pt-24 pb-32 text-center border-t border-outline-variant/20"
      data-no-matrix-hover
    >
      <h2 className="font-headline text-4xl md:text-6xl font-bold mb-6" data-no-matrix-hover>
        Ready to anchor your agents?
      </h2>

      <p className="font-body text-lg text-on-surface-variant max-w-2xl mx-auto mb-10">
        Install the Agent Harbor CLI in one command, then point it at your repository.
      </p>

      <div className="flex flex-col items-center gap-6">
        <InstallCommand />

        <div className="flex flex-wrap items-center justify-center gap-x-8 gap-y-3">
          <a
            href={macosDmgUrl}
            className="font-label text-sm font-bold text-primary hover:underline"
          >
            Download for macOS (Apple Silicon) →
          </a>
          <a
            href={linuxPortableUrl}
            className="font-label text-sm font-bold text-primary hover:underline"
          >
            Download for Linux (x86_64) →
          </a>
          <a
            href={installDocsUrl}
            className="font-label text-sm font-medium text-on-surface-variant hover:text-primary transition-colors duration-300"
          >
            Distro packages and Homebrew
          </a>
          <a
            href={docsUrl}
            className="font-label text-sm font-medium text-on-surface-variant hover:text-primary transition-colors duration-300"
          >
            Read the docs
          </a>
          <a
            href={loginUrl}
            className="font-label text-sm font-medium text-on-surface-variant hover:text-primary transition-colors duration-300"
          >
            Log in to the hosted platform
          </a>
        </div>
      </div>
    </section>
  );
}
