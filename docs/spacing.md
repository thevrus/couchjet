# Spacing

One spacing system for the site, the Apple app and the Android app. Every gap, padding and margin is a multiple of 4 and comes from a token. Which token comes from how closely the two things are related, never from how it looks on one screen.

## Scale

| Token | px / pt / dp | Relationship (Gestalt) | Typical use |
| --- | --- | --- | --- |
| `none` | 0 | One object | Joined segments, flush stacks |
| `bond` | 4 | Parts of one element | Icon and its inline label, value and its unit, a title and its one-line subtitle |
| `item` | 8 | Siblings inside one control or row | Buttons in a toolbar, chips in a row, rows in a tight menu, a row's leading icon to its text block, a small heading to its content |
| `related` | 12 | Members of one group | List rows, form fields in one fieldset, a control's vertical padding |
| `inset` | 16 | Inside a container | Card padding, small control horizontal padding |
| `group` | 24 | Groups inside one surface | Heading block to its content, one settings group to the next, sheet and dialog padding, large capsule button horizontal padding, compact screen margin |
| `block` | 32 | Blocks inside one region | Columns of a grid, a figure beside its text, wide screen margin |
| `region` | 48 | Regions of one screen | Sidebar to content, hero copy to its artifact, a screen's header to the content below it |
| `section` | 64 / 96 / 128 | Sections of a page (site only) | Between landing-page sections, steps up at `md` and `lg` |

The numeric scale underneath is 4 × n: 4, 8, 12, 16, 20, 24, 32, 40, 48, 64, 80, 96, 128. Use a semantic token when one fits; fall back to the numeric step only for geometry that has no relationship (a fixed control height, a hit-target size).

## Rules

1. **Proximity.** Things that belong together sit closer than things that don't. The gap between two elements is the token of their closest shared parent relationship.
2. **Nesting.** Each level out is at least one step larger than the level inside it. Rows in a group (`related`) < groups in a surface (`group`) < regions (`region`). Never the reverse: an outer gap smaller than an inner one merges the groups.
3. **Common region.** A container's padding is at least the gap between its children, so the children read as one group inside it. Gaps between bordered or filled containers may be smaller than their padding, because the edge already separates them.
4. **Similarity.** The same relationship uses the same token everywhere: every icon-to-label is `bond`, every sheet padding is `group`, the screen margin is `group` on compact and `block` on wide, on every platform.
5. **Heading belongs below.** A heading sits closer to the content it introduces (`related` or `group`) than to the content above it (one step larger).

## Not spacing

Strokes and hairlines (1–2 px), corner radii, fixed control sizes, safe-area insets, hardware geometry (notch, stick dead-zones) and scaled replicas of app UI drawn in `em` or `cqw` inside a device frame on the site are not spacing tokens. An optical nudge of 1–2 px is allowed only with a comment saying what it corrects.
