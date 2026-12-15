# Design

The look and layout of the web GUI served at `/ui` by `schemacard serve --http` ([web-ui](works/web-ui/spec.md)). The source of truth is `src/ui/style.css` and `templates/*.html`; this page says what they follow and why. Keep a new page in the same look (skill `trysm:anti-generic-design`, [web-ui-7](works/web-ui/decisions.md)).

## Look

- Terminal-like: monospace everywhere, high contrast, dark by default ([web-ui-5](works/web-ui/decisions.md)). The stack is `ui-monospace, "SFMono-Regular", Menlo, Consolas, "DejaVu Sans Mono", "Liberation Mono", monospace` (`--font`), 14px with a 1.5 line height. No web font, image or external resource: one stylesheet embedded in the binary and served at `/ui/style.css` ([web-ui-3](works/web-ui/decisions.md)).
- A light scheme applies under `prefers-color-scheme: light` ([web-ui-7](works/web-ui/decisions.md)); there is no switch. The stylesheet declares `color-scheme: dark light`.
- Five colours, all CSS variables on `:root`, redefined for the light scheme:

  | Variable | Use | Dark | Light |
  |----------|-----|------|-------|
  | `--bg` | page and field background | `#0c0c0c` | `#fbfaf5` |
  | `--fg` | text | `#e8e8e8` | `#111111` |
  | `--dim` | secondary text, table headers, author and date | `#9a9a9a` | `#5c5c5c` |
  | `--line` | borders, the selected source row | `#3a3a3a` | `#b8b8b0` |
  | `--accent` | links, captions, focus ring, flags, errors, search marks | `#ffb000` (amber) | `#9a4a00` |

  One accent only; a new colour needs a decision.
- Square corners (no `border-radius`), 1px lines, no shadow, no icon. Prompt marks: a `_` cursor after the name (a `span.cursor` in the template, coloured by CSS); from CSS, `>` after the label of the search and login fields, `> ` before the open source, `! ` before an error.

## Layout

- A top bar: the name `schemacard_` linking to `/ui`, the search field (label `search >`, button `go`), the links `glossary` and `review`, and a `logout` button only when a token is set ([web-ui-7](works/web-ui/decisions.md), [web-ui-32](works/web-ui/decisions.md), [web-ui-42](works/web-ui/decisions.md)).
- Below it, two columns: a left column 18rem wide listing every source, where only the selected source opens into its schemas and tables ([web-ui-15](works/web-ui/decisions.md)), and the main pane. Under 40rem wide the columns stack and the bar stacks.
- Pages: the login form (bar and form only, no column), `/ui` and the source page, the table view, search results, the review queue, the glossary list and a term page, and the edit, note and add-term forms.

## Tables, not cards

Everything is a table with a caption in the accent colour, a heading row in `--dim`, and 1px lines: the left column, the columns of a table, foreign keys, notes, review rows, search hits. Counts in captions are two digits (`04 sources`). Key-value blocks (a table's facts) are tables with the label as `th`. Free text keeps its line breaks and wraps (`td.text`). Small states are flags: a bordered accent word (`dropped`), a dropped column is dimmed and struck through. A search match is `<mark>` in the accent colour. Links are accent coloured; the objects in a list link to their table view by id ([web-ui-16](works/web-ui/decisions.md)).

## Forms

Plain HTML forms, no script ([web-ui-4](works/web-ui/decisions.md)). Fields, buttons and textareas share the page background, a 1px `--line` border and the page font; a button's border and text turn accent on hover; every focusable element has a 2px accent outline on `:focus-visible`. The edit, note and add-term pages are a form around a table whose caption names the action (`edit description`), with a textarea and a button named for the action (`save`, `add note`, `add term`) beside a link back. The review queue puts `approve`/`reject` (or `confirm`/`discard`) buttons in each row, each its own inline form. A form that acts on what a page showed carries a version of it (an id or a hash), so a stale write is refused ([web-ui-24](works/web-ui/decisions.md), [web-ui-36](works/web-ui/decisions.md), [web-ui-38](works/web-ui/decisions.md)). The login form has one password field `token >`.

## Errors

Inside the layout, so the left column stays; the one bare page is axum's default 404 for a `/ui` path no route matches ([audit-2026-12-15-2](works/audit-2026-12-15/decisions.md)):

- An error is marked `! ` in the accent colour with `role="alert"`: a table row inside the form it belongs to (edit, note, add term, search, `not found`), or a paragraph above the review queue and on the login form. A wrong token is `wrong token` on the login form (401).
- 404 (an unknown id, ref or term): the `not found` page with the message and a hint to pick a source; for an unknown review id, the review queue with the error above it ([web-ui-23](works/web-ui/decisions.md), [web-ui-42](works/web-ui/decisions.md)).
- 400 (a blank field, an empty search): the same form again with the store's error and the typed text kept ([web-ui-23](works/web-ui/decisions.md), [web-ui-18](works/web-ui/decisions.md)).
- 409 (a stale write, a term that already exists): nothing was written; the page shows the store's error, and for a description the newer text and the typed one ([web-ui-24](works/web-ui/decisions.md), [web-ui-32](works/web-ui/decisions.md), [web-ui-42](works/web-ui/decisions.md)).
- 403 (a `Host` or `Origin` not allowed) is a bare status with no page.

## No JavaScript

Full page loads only; a write answers 303 to a page that reads it back ([web-ui-4](works/web-ui/decisions.md)). The Content-Security-Policy has no `script-src` and `default-src 'none'`, so a script could not run even if one were injected. Catalog text is always escaped.
