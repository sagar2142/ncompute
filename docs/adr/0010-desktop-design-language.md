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

## Update 2026-11-23: app layout
The tokens and status rules above are unchanged. The shell became a product layout: a first-run onboarding flow
(welcome, engine checks, join code, job environments), a Home page about this computer (sharing switch, engine
and environment state, live gauges, the group, recent activity), an Engine page, and a top bar that always shows
health, the sharing switch and **Stop everything**. Navigation is grouped by *This computer*, *Group*, *Work* and
*Insights*. Icons are one 16 px stroke set drawn for the app (`components/icons.tsx`).

## Update 2026-11-23: a fixed window and one shape language
- **The window never scrolls as a whole.** The sidebar and the top bar are fixed; only the page area scrolls, and
  only vertically (`html`, `body`, `#root` do not scroll or bounce). Wide tables scroll inside their card. Below
  1120 px the sidebar collapses to an icon rail (it can be expanded on demand).
- **Every page uses the same container**: 1200 px maximum width, 32 px gutters, a 22 px title with an optional
  subtitle and actions, sections 20 px apart, and the Engine page's main + side column grid (`Page`, `Columns`,
  `Stack`, `Card` in `components/ui.tsx`). Card headers and bodies share one 20 px inset, so edges align across
  cards and pages.
- **No pill or capsule shapes.** Cards 8 px corners, buttons and inputs 6 px, tags 4 px, bars 2 px; the sharing
  switch is square-cornered; status markers are small squares. Status tags keep icon + label.
- **Accounts** (ADR-0019): signed out, the app shows a split sign-in / create-account screen; the top bar has an
  account menu (Account, Security, Sign out) and an Account page holds profile, password and sign-out.
- **Computers** shows every computer in the group as a card of live conditions (processor load and temperature,
  memory, graphics load, temperature and memory, power, what it shares, the network link to this computer) and a
  detail view with charts recorded while the app is open, per-part health, shared capacity, hardware, links and
  job environments.

## Update 2026-12-02: task-first navigation
- The sidebar holds five sections instead of thirteen pages: **Home**, **Run jobs** (Jobs, Move a job),
  **My group** (Computers, Groups & invites, Capacity), **This PC** (Sharing, Hardware, Engine, Performance) and
  **Settings** (Account, Security, About & updates). The pages of a section are tabs under the top bar; arrow keys
  move between tabs. Each section reopens on the tab last used in it.
- A primary **Run a job** action sits at the top of the sidebar.
- Page ids are still the routing unit, so `#devices/<id>` and other deep links keep working.
- Waiting jobs explain themselves in plain language, per computer, with who can unblock them (you, the
  computer's owner, or nobody: it clears by itself). The scheduler's own words stay one click away.

## Update 2026-12-03: messages without borders; critical is red
- Inline messages (`Notice`, the job estimate, "why is this job waiting") have **no border and no side bar**. A faint
  tint blends them into the card; colour sits only on the icon.
- Warnings and errors use the amber **warm** colour. The magenta that `--critical` used to be is gone: critical is
  now a true red (`#b42318` light, `#ef5350` dark), as the status rule above always said.

## Update 2026-12-03: no outlines on controls; aligned cards
- Nothing has a 1px outline: status badges, tags, switches, segmented controls, buttons, text fields, inset boxes,
  menus and toasts. A soft fill marks them (`surface-2`/`surface-3`, the status `*-soft` tints) and a new `raised`
  token (white in light, `#302f2c` in dark) lifts menus, toasts and the selected segment. Text fields show a focus
  ring. Thin dividers between sections and table rows stay.
- Cards side by side end on the same line: `Columns` stretches its cells, and the last card of a `Stack` fills the
  rest. Card headers have one fixed height, so the header dividers line up across a row.

## Update 2026-12-15: pages react to the room they have
- **The window can be small**: 560 × 440 at least, so it fits half of a laptop screen. Before, it could not be
  narrower than 1024.
- **Breakpoints follow the page, not the window.** `Page` is a CSS container (`@container/page`); its parts switch
  at the width the page really has, which differs by 170 px between the folded and the open sidebar. Two columns
  need 820 px, three 1200 px. A pane that is narrower than its page (the opened job next to the job list) is a
  container of its own.
- **One width for every page**: 1480 px at most (before: 1200 or 1520 depending on the page), with the tabs on the
  same line as the content.
- **Jobs on a narrow page** show either the list or what was opened, with a way back. What was opened starts at its
  top.
- Below 860 px the opened sidebar lies over the page.
- **Nothing is cut off silently**: names, paths and reasons wrap. Only a one-line list row may end in "…", with the
  full text on hover. Records with long texts (rebalancing decisions, peer keys, the audit log) are lists, not
  tables.
- **Nothing moves without need.** Live meters jump to the new value, and a job that reports no progress shows how
  long it has run instead of an endless bar. Each moving element makes the window draw 100 frames a second: one
  such bar on Home cost half a processor core for as long as the job ran. Short waits keep a moving bar, in steps.
- **Readings are shared and paused** (`lib/poll.ts`): one request per question however many parts of the screen
  show it, the last answer at once when a page is opened again, no drawing when nothing changed, and no requests
  while the window is minimized or in the tray (job alerts excepted). WebView2 does not report those states, so
  the desktop shell does (`window-visible`).

## Update 2026-12-15: a sixth section, AI
- **AI** (Chat, Models, Train) stands between Run jobs and My group ([ADR-0034](0034-ai-menu-and-chat-without-a-port.md)).
  Run jobs keeps everything that is not a model or a training; its gallery has one tile that leads to AI.
- **Chat** fills the height of the page: the conversations at the side (above the messages when the page is
  narrow), the text box always in view. The box around the text field shows the focus, not the field.
- What a model writes is shown as text. Its links cannot be clicked and its pictures are not loaded.
