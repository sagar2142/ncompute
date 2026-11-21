# ADR-0010: Desktop design language

- Status: accepted
- Date: 2026-11-21
- Owners: desktop

## Context
This is infrastructure software, and owners have to trust it with their hardware. Generic
"AI product" styling (blue/violet gradients, neon accents, yellow highlights) works against
that trust.

## Decision
- Neutral graphite and warm-stone surfaces; text contrast at least WCAG AA.
- One brand accent, a deep pine green, used only for primary actions and focus rings.
- No blue, indigo or violet accents, no yellow, and no decorative gradients or glows.
- Status colors are semantic and reserved for state: healthy (green), warm (burnt amber),
  throttling (rust), critical (red), unavailable (gray). A status color always comes with a
  text label, never color alone.
- Light and dark themes share one token set (CSS variables).
- Layouts are dense and tabular, with tabular numerals for telemetry. Charts are small
  multiples of real time series and are never decorative.

## Consequences
Every color comes from tokens in `apps/desktop/src/styles/tokens.css`. Hard-coded colors in
components fail review.
