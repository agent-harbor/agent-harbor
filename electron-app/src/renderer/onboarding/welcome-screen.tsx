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
      <ul>
        <li>Platform setup (macOS only)</li>
        <li>Agent configuration</li>
        <li>Credential management</li>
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
