/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

interface WelcomeScreenProps {
  onNext: () => void;
}

export const WelcomeScreen = (props: WelcomeScreenProps) => {
  const handleExit = async () => {
    await (window as any).electron.wizardClose();
  };

  return (
    <div class="welcome-content">
      <h2>Welcome to Agent Harbor</h2>
      <p>Let's set up your AI coding environment. This wizard will guide you through:</p>
      {/* In the order the steps run (User-Onboarding.md § GUI Step 1). */}
      <ul>
        <li>Connecting your Agent Harbor account and syncing your credential vault</li>
        <li>Choosing a theme</li>
        <li>Choosing how Agent Harbor runs on this computer</li>
        <li>Platform setup (macOS only)</li>
        <li>
          Coding agent &amp; browser credential setup (automatically skipping credentials already in
          your vault)
        </li>
      </ul>
      <div class="wizard-footer">
        <button type="button" class="btn-secondary" onClick={handleExit}>
          Exit
        </button>
        <button type="button" class="btn-primary" onClick={props.onNext}>
          Get Started
        </button>
      </div>
    </div>
  );
};
