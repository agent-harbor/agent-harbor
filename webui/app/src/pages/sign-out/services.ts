/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the sign-out page's ViewModel may reach (WTA-AREQ3, WTA-AREQ10).
 */

export interface SignOutServices {
  /** Ends this browser's session at the hub; false when the hub could not be reached. */
  signOut: () => Promise<boolean>;
  /** The sign-in page to land on after signing out. */
  signInPage: () => Promise<string>;
  /** Leaves the app for `url`, replacing this page in the history. */
  leave: (url: string) => void;
}
