# Agent Harbor Design System

## Purpose

This document is the canonical design system reference for all Agent Harbor products. Visual review sub-agents read this file to evaluate screenshots against a consistent standard.

## Color Palette

### Brand Colors

- **Brand Primary**: `#00fff7` (cyan neon) — `text-brand`, `bg-brand`, `border-brand`
- **Brand Hover**: `#00e0d9`
- **Brand Light**: `rgba(0, 255, 247, 0.1)` — subtle backgrounds
- **Brand Glow**: `rgba(0, 255, 247, 0.5)` — shadow effects

### Background Scale (dark theme)

- **Page**: `#030712` (`bg-gray-950`) — outermost background
- **Cards/Panels**: `#0d1117` (`bg-[#0d1117]`) — elevated surfaces
- **Dropdowns/Overlays**: `#111827` (`bg-gray-900`)
- **Hover**: `#1f2937` (`bg-gray-800`) — interactive hover state
- **Deep Background**: `#0a0f1a` (`bg-gray-975`)

### Text Colors

- **Primary**: `#e5e7eb` (`text-gray-200`)
- **Secondary**: `#9ca3af` (`text-gray-400`)
- **Muted**: `#6b7280` (`text-gray-500`)
- **Headings**: `#ffffff` (`text-white`)

### Border Colors

- **Standard**: `#1f2937` (`border-gray-800`)
- **Subtle**: `rgba(255,255,255,0.1)` (`border-white/10`)
- **Active/Selected**: `rgba(0,255,247,0.5)` (`border-cyan-400/50`)

### Status Colors

- **Success/Completed**: `text-green-400` / `bg-green-400/20`
- **Active/Running**: `text-orange-400`
- **Error/Failed**: `text-red-400` / `bg-red-400/20`
- **Warning/Paused**: `text-yellow-400`
- **Stopped/Inactive**: `text-gray-500`

## Typography

### Font Families

- **Body/UI**: Manrope (variable weight 200-800), sans-serif
- **Code/Monospace**: JetBrains Mono (400-700), fallback: Fira Code, ui-monospace

### Size Scale

- **Micro**: `text-[9px]` — footer shortcuts, timestamps
- **Card Text**: `text-[11px] font-mono` — session card content
- **Small UI**: `text-xs` (12px) — labels, badges, secondary info
- **Body**: `text-sm` (14px) — default body text, form inputs
- **Subheading**: `text-lg` (18px) — section titles
- **Heading**: `text-xl` / `text-2xl` — page titles

### Weight Usage

- **Normal**: `font-normal` (400) — body text
- **Medium**: `font-medium` (500) — labels, nav items
- **Semibold**: `font-semibold` (600) — active nav, card titles
- **Bold**: `font-bold` (700) — page headings

## Spacing

### Card Patterns

- **Card padding**: `p-4` (16px) standard, `p-6` (24px) for larger sections
- **Card gap**: `gap-3` (12px) between cards in a list
- **Section spacing**: `space-y-6` (24px) between page sections
- **Header padding**: `px-6 py-3` — sidebar/nav header areas

### Component Spacing

- **Form gap**: `space-y-4` between form fields
- **Button padding**: `px-4 py-2` standard, `px-3 py-1` compact
- **Badge padding**: `px-2 py-0.5` or `px-3 py-1`

## Component Patterns

### Cards & Surfaces

- Border radius: `rounded-lg` (8px) standard, `rounded-xl` (12px) for main cards
- Border: `border border-gray-800/60`
- Shadow: none by default; `hover:shadow-[0_0_15px_rgba(0,255,247,0.06)]` on hover
- Background: `bg-[#0d1117]` or `bg-gray-900`

### Buttons

- Primary: `bg-brand text-gray-950 hover:bg-brand-hover` — filled cyan
- Secondary: `border border-gray-700 text-gray-300 hover:bg-gray-800`
- Danger: `bg-red-600 hover:bg-red-700 text-white`
- Always: `cursor-pointer`, `disabled:opacity-50 disabled:cursor-not-allowed`
- Rounded: `rounded-md` or `rounded-lg`

### Focus States

- `focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-cyan-400`

### Scrollbars

- Track: `#030712`, Thumb: `#374151`, Active: `#00fff7`
- Width: 10px standard, 8px for code blocks

## Responsive Breakpoints

- **Wide** (>=1200px): Multi-column grid layouts
- **Medium** (768-1199px): Single column
- **Mobile** (<768px): Full width, stacked layout

## Visual Effects

- **Neon glow**: `text-shadow: 0 0 10px rgba(0,255,247,0.5)` (`.neon-text`)
- **Grid background**: `.bg-grid-pattern` — subtle cyan dot grid on dark bg
- **Backdrop blur**: `backdrop-blur-md` for overlays/modals

## Accessibility

- Reduced motion: animations disabled under `prefers-reduced-motion: reduce`
- High contrast mode: `.high-contrast` class available
- Focus rings: visible on keyboard navigation, hidden on mouse

## Brand Reference

For logo, gradient palette (12 colors), and name usage rules, see [Brand-Style-Guide.md](../Brand-Style-Guide.md).
