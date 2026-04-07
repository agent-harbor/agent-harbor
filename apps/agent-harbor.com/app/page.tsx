/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import Navbar from './components/layout/Navbar';
import Footer from './components/layout/Footer';
import Hero from './components/sections/Hero';
import Capabilities from './components/sections/Capabilities';
import CompatibleCarousel from './components/sections/CompatibleCarousel';
import Workflow from './components/sections/Workflow';
import CTASection from './components/sections/CTASection';
import MatrixBackground from './components/MatrixBackground';
import { ConsentManager } from './components/ui/ConsentManager';

export default function Home() {
  return (
    <>
      {/* Interactive matrix "+" background */}
      <MatrixBackground />

      <Navbar />
      <main className="relative z-10">
        <Hero />
        <Capabilities />
        <CompatibleCarousel />
        <Workflow />
        <CTASection />
      </main>
      <Footer />
      <ConsentManager />
    </>
  );
}
