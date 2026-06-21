/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M2: Auth Page Component Tests
 *
 * Tests that the auth route components render the expected form fields and
 * display validation errors on submission.
 */

import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@solidjs/testing-library';

// Mock @solidjs/router
vi.mock('@solidjs/router', () => ({
  A: ({ children, href, ...props }: any) => (
    <a href={href} {...props}>
      {children}
    </a>
  ),
  useNavigate: () => vi.fn(),
  useSearchParams: () => [{}],
  useParams: () => ({ token: 'test-token' }),
}));

// Mock @solidjs/meta
vi.mock('@solidjs/meta', () => ({
  Title: ({ children }: any) => <title>{children}</title>,
}));

// Mock api client
vi.mock('~/lib/api', () => ({
  apiClient: {
    signin: vi.fn(),
    signup: vi.fn(),
    resetPassword: vi.fn(),
    confirmResetPassword: vi.fn(),
  },
}));

// The auth routes are platform features gated behind `PlatformOnly feature="auth"`.
// These component tests exercise the *commercial* (auth-enabled) rendering path,
// so we provide a PlatformContext whose `auth` capability is true. The
// complementary local-mode degradation (auth=false → UpgradeCTA) is asserted by
// `local-mode-shell.test.tsx::e2e_local_mode_auth_cta`.
vi.mock('~/contexts/PlatformContext', () => {
  const authEnabled = {
    mode: 'hosted' as const,
    auth: true,
    billing: true,
    teams: true,
    managedExecutors: true,
    pdfExport: true,
  };
  return {
    usePlatform: () => ({
      capabilities: () => authEnabled,
      loading: () => false,
      user: () => null,
      authStatus: () => 'authenticated' as const,
      sessionLoading: () => false,
      authRequired: () => true,
      authenticated: () => true,
      isPlatformAdmin: () => false,
    }),
  };
});

import LoginRoute from '../login';
import SignUpRoute from '../signup';
import ResetPasswordRoute from '../reset-password';
import DeviceVerificationRoute from '../device';

describe('M2: Auth Page Tests', () => {
  afterEach(() => {
    cleanup();
  });

  // ===========================================================================
  // Sign In Page
  // ===========================================================================
  describe('LoginRoute', () => {
    it('renders email and password inputs', () => {
      render(() => <LoginRoute />);

      const emailInput = screen.getByLabelText('Email');
      expect(emailInput).toBeTruthy();
      expect(emailInput.getAttribute('type')).toBe('email');

      const passwordInput = screen.getByLabelText('Password');
      expect(passwordInput).toBeTruthy();
      expect(passwordInput.getAttribute('type')).toBe('password');
    });

    it('renders sign in button', () => {
      render(() => <LoginRoute />);

      const button = screen.getByRole('button', { name: 'Sign In' });
      expect(button).toBeTruthy();
    });

    it('renders links to signup and password reset', () => {
      render(() => <LoginRoute />);

      const signUpLink = screen.getByText('Sign up');
      expect(signUpLink).toBeTruthy();
      expect(signUpLink.getAttribute('href')).toBe('/auth/signup');

      const forgotLink = screen.getByText('Forgot password?');
      expect(forgotLink).toBeTruthy();
      expect(forgotLink.getAttribute('href')).toBe('/auth/reset-password');
    });

    it('shows validation errors on empty submit', async () => {
      render(() => <LoginRoute />);

      const button = screen.getByRole('button', { name: 'Sign In' });
      await fireEvent.click(button);

      // Should show email error
      expect(screen.getByText('Email is required')).toBeTruthy();
      // Should show password error
      expect(screen.getByText('Password is required')).toBeTruthy();
    });
  });

  // ===========================================================================
  // Sign Up Page
  // ===========================================================================
  describe('SignUpRoute', () => {
    it('renders all required form fields', () => {
      render(() => <SignUpRoute />);

      expect(screen.getByLabelText('Name')).toBeTruthy();
      expect(screen.getByLabelText('Email')).toBeTruthy();
      expect(screen.getByLabelText('Password')).toBeTruthy();
      expect(screen.getByLabelText('Confirm Password')).toBeTruthy();
    });

    it('renders terms checkbox', () => {
      render(() => <SignUpRoute />);

      const checkbox = screen.getByRole('checkbox');
      expect(checkbox).toBeTruthy();
    });

    it('renders create account button', () => {
      render(() => <SignUpRoute />);

      const button = screen.getByRole('button', { name: 'Create Account' });
      expect(button).toBeTruthy();
    });

    it('renders link to sign in', () => {
      render(() => <SignUpRoute />);

      const link = screen.getByText('Sign in');
      expect(link).toBeTruthy();
      expect(link.getAttribute('href')).toBe('/auth/login');
    });

    it('shows validation errors on empty submit', async () => {
      render(() => <SignUpRoute />);

      const button = screen.getByRole('button', { name: 'Create Account' });
      await fireEvent.click(button);

      expect(screen.getByText('Name is required')).toBeTruthy();
      expect(screen.getByText('Email is required')).toBeTruthy();
      expect(screen.getByText('Password is required')).toBeTruthy();
    });
  });

  // ===========================================================================
  // Reset Password Page
  // ===========================================================================
  describe('ResetPasswordRoute', () => {
    it('renders email input for requesting reset', () => {
      render(() => <ResetPasswordRoute />);

      const emailInput = screen.getByLabelText('Email');
      expect(emailInput).toBeTruthy();
    });

    it('renders send reset link button', () => {
      render(() => <ResetPasswordRoute />);

      const button = screen.getByRole('button', { name: 'Send Reset Link' });
      expect(button).toBeTruthy();
    });

    it('renders link back to sign in', () => {
      render(() => <ResetPasswordRoute />);

      const link = screen.getByText('Back to Sign In');
      expect(link).toBeTruthy();
    });

    it('shows validation error on empty submit', async () => {
      render(() => <ResetPasswordRoute />);

      const button = screen.getByRole('button', { name: 'Send Reset Link' });
      await fireEvent.click(button);

      expect(screen.getByText('Email is required')).toBeTruthy();
    });
  });

  // ===========================================================================
  // Device Verification Page (RFC 8628 /device approval VIEW)
  // ===========================================================================
  describe('DeviceVerificationRoute', () => {
    it('renders the device-code input and approve/deny actions', () => {
      render(() => <DeviceVerificationRoute />);

      expect(screen.getByLabelText('Device code')).toBeTruthy();
      expect(screen.getByRole('button', { name: 'Approve' })).toBeTruthy();
      expect(screen.getByRole('button', { name: 'Deny' })).toBeTruthy();
    });

    it('approves a valid code and shows the success state', async () => {
      const fetchMock = vi.fn(
        async (_url: string, _init?: RequestInit) =>
          new Response(JSON.stringify({ message: 'Device approved' }), {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          }),
      );
      vi.stubGlobal('fetch', fetchMock);

      render(() => <DeviceVerificationRoute />);

      const input = screen.getByLabelText('Device code') as HTMLInputElement;
      await fireEvent.input(input, { target: { value: 'BCDF-GHJK' } });
      await fireEvent.click(screen.getByRole('button', { name: 'Approve' }));

      // The VM POSTs the normalized code to the approve endpoint.
      expect(fetchMock).toHaveBeenCalledWith(
        '/api/v1/auth/device/approve',
        expect.objectContaining({ method: 'POST' }),
      );
      const init = fetchMock.mock.calls[0]![1] as RequestInit;
      expect(JSON.parse(init.body as string)).toEqual({ userCode: 'BCDF-GHJK' });

      expect(await screen.findByText(/Device approved/i)).toBeTruthy();

      vi.unstubAllGlobals();
    });

    it('shows the expired state when the server reports no pending authorization', async () => {
      const fetchMock = vi.fn(
        async (_url: string, _init?: RequestInit) =>
          new Response(JSON.stringify({ error: 'not_found' }), {
            status: 404,
            headers: { 'Content-Type': 'application/json' },
          }),
      );
      vi.stubGlobal('fetch', fetchMock);

      render(() => <DeviceVerificationRoute />);

      await fireEvent.input(screen.getByLabelText('Device code'), {
        target: { value: 'BCDF-GHJK' },
      });
      await fireEvent.click(screen.getByRole('button', { name: 'Approve' }));

      expect(await screen.findByText(/expired or was already used/i)).toBeTruthy();

      vi.unstubAllGlobals();
    });
  });
});
