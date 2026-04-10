/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

'use client';

import * as React from 'react';
import { sanitizeFormData } from '../../utils/validation';

/**
 * NOTE: The new design uses a simplified email-only waitlist form.
 * The existing backend API (NEXT_PUBLIC_WORKER_URL/api/submit) expects
 * additional fields: name, primaryRole, affiliation, etc.
 *
 * This component sends only the email with placeholder values for required
 * backend fields. If the backend enforces strict validation on those fields,
 * the submission may fail. The backend should be updated to support an
 * email-only waitlist endpoint, or the required fields should be made optional.
 */

export default function CTASection() {
  const [email, setEmail] = React.useState('');
  const [isSubmitting, setIsSubmitting] = React.useState(false);
  const [submitStatus, setSubmitStatus] = React.useState<{
    type: 'success' | 'error' | null;
    message: string;
  }>({ type: null, message: '' });

  const handleSubmit = async (e: React.FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    setIsSubmitting(true);
    setSubmitStatus({ type: null, message: '' });

    if (!email.trim()) {
      setSubmitStatus({ type: 'error', message: 'Please enter your email address.' });
      setIsSubmitting(false);
      return;
    }

    try {
      const sanitizedData = sanitizeFormData({
        name: 'Waitlist User',
        email: email.trim(),
        primaryRole: 'Hobbyist',
        affiliation: 'Prefer not to say',
      });

      const workerUrl = process.env.NEXT_PUBLIC_WORKER_URL || 'http://localhost:8787';

      const response = await fetch(`${workerUrl}/api/submit`, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          'x-api-key': process.env.NEXT_PUBLIC_API_KEY || '',
        },
        body: JSON.stringify(sanitizedData),
      });

      if (!response.ok) {
        let errorData: { message?: string } = {};
        try {
          errorData = await response.json();
        } catch {
          // If response is not JSON, use status code
        }

        if (response.status === 409) {
          throw new Error('This email is already registered.');
        }
        throw new Error(errorData.message || 'Failed to submit. Please try again.');
      }

      await response.json();
      setSubmitStatus({
        type: 'success',
        message: 'Thank you! You have been added to the waitlist.',
      });
      setEmail('');
    } catch (error) {
      setSubmitStatus({
        type: 'error',
        message: error instanceof Error ? error.message : 'Failed to submit. Please try again.',
      });
    } finally {
      setIsSubmitting(false);
    }
  };

  return (
    <section
      id="early-access"
      className="max-w-5xl mx-auto px-8 pt-24 pb-32 text-center border-t border-outline-variant/20"
      data-no-matrix-hover
    >
      <h2 className="font-headline text-4xl md:text-6xl font-bold mb-8" data-no-matrix-hover>
        Ready to anchor your agents?
      </h2>

      <form onSubmit={handleSubmit} className="max-w-md mx-auto relative group">
        <input
          type="email"
          placeholder="Enter your email"
          value={email}
          onChange={e => setEmail(e.target.value)}
          name="email"
          autoComplete="email"
          required
          className="w-full bg-surface-container border-b border-outline-variant focus:border-primary transition-all p-4 pr-32 outline-none font-body text-on-surface"
        />
        <button
          type="submit"
          disabled={isSubmitting}
          className="absolute right-2 top-2 bottom-2 bg-primary text-on-primary px-6 font-bold font-label text-sm hover:shadow-[0_0_20px_#8ff5ff] transition-all disabled:opacity-50 cursor-pointer"
        >
          {isSubmitting ? 'Joining...' : 'Join Waitlist'}
        </button>
      </form>

      {submitStatus.type && (
        <p
          className={`mt-4 text-sm font-label ${
            submitStatus.type === 'success' ? 'text-emerald-400' : 'text-error'
          }`}
        >
          {submitStatus.message}
        </p>
      )}

      <p
        className="mt-8 text-xs font-label uppercase tracking-widest text-on-surface-variant"
        data-no-matrix-hover
      >
        Early access programme. apply now.
      </p>
    </section>
  );
}
