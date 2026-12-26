# Site design rules

Rules for the Couchjet website in `site/` (landing page, guides). Each one comes from a correction the owner made. The comment under a rule holds the date and their words. A why marked *inferred* was not confirmed by the owner: follow the rule, but don't stretch its reasoning to new cases.

## Typography

- **Tanker is for the COUCHJET wordmark only (nav, footer, comparison column head). All other text is the system sans (`--font-sans`, `--font-display`). Never add a display or serif webfont.**
  Why (*inferred*): decorative faces looked off-brand next to the Apple-style app.
  <!-- 2026-11-30: "ugly font" (Array, then Gambarino); "rework hero text design, i don;t like the font" (Sentient); "keep hero text just text align center and vertical centered plain jane"; "in comparison sheet use coucjhet logo font" -->

- **Use only the `--text-*` size tokens. Caption (14px) is the smallest text; UI is 16px; body is 18px. Never write an arbitrary size such as `text-[1.25rem]`.**
  Why (*inferred*): smaller text was hard to read.
  <!-- 2026-11-30: "decrease letter spacings more, and bump lil font sizes" -->
  <!-- 2026-12-02: "bump section titles font size lil bit on desktop" (h2 max 3rem to 3.5rem); "for headings decrease lil bit letter spacing and line height" (tracking -0.005em tighter on each heading token, h2 line-height 1.1 to 1.05, display 1.05 to 1.02, h3 1.2 to 1.15) -->

- **Body and lead paragraphs are regular weight. Never bold or semibold a paragraph for emphasis; shorten the copy instead.**
  Why (*inferred*): a bold paragraph competes with its heading.
  <!-- 2026-11-30: "style semibold and more concise", then "undo semibold" -->

## Color

- **Readable text on white is `text-ink/88` or darker. Never use a lower opacity for text someone has to read.**
  Why: "so easy to read".
  <!-- 2026-11-30: "make thin fonts lil darker so easy to read"; "lil darker"; "make sure other fonts also darker" -->

- **`--color-orange` marks only Couchjet's wins: Couchjet's comparison column (head, checks, tint). Never use blue for that, and never use orange for anything else.**
  Why (*inferred*): blue reads as PlayStation, so the win needs its own color.
  <!-- 2026-11-30: "60 on your Mac. use orange color here"; "use orange here too"; "make the column tint orange too"; "make sure couchjet looking way more winning" -->

- **Gloss shader backdrops (hero, OG image) match `src/assets/poster.jpg`: near-black, abstract, with blue highlights. To darken one, deepen the mid-tones in `src/lib/gloss.frag.ts`; don't only lower the overall `lit` brightness.**
  Why (*inferred*): a bright backdrop fights the text, and a flat dim loses the highlights.
  <!-- 2026-11-30: "darker hero"; "even darker"; "make darker and more glassy"; "higlight more blue lights"; "site/src/assets/poster.jpg make hero look like this"; "site/src/assets/poster.jpg i like this bg". A plain `lit` 0.8 to 0.5 dim was answered with "undo". -->

## Surfaces

- **The primary button on a dark backdrop is solid white with ink text, with a light gloss and a little depth. Never a glass or tinted button.**
  Why (*inferred*): a glass button read weak on the shader.
  <!-- 2026-11-30: "make CTA white" (after a frosted-glass button); "make button lil shiny lil more 3d" -->

- **Panels that float over the hero (the download menu) are dark liquid glass: backdrop `brightness(0.85)`. Never light frost.**
  Why (*inferred*): white text is hard to read on light glass.
  <!-- 2026-11-30: "make this liquid glass"; 2026-12-01: "make glass in dropdown menu darker"; 2026-12-02: "too transparent, make it more blurred/glassier" (blur 40px frost, blur before the refraction filter) -->

- **Icons come from `@lucide/astro`, all in the same outline style. Never hand-draw an icon. Brand marks (the PS logo) are the only inline-SVG exception.**
  Why (*inferred*): hand-drawn icons broke the single style.
  <!-- 2026-11-30: "stick to same icons style"; "pull icons from the lib, don't create new icons" -->

- **A screenshot inside a device frame is never letterboxed and never cropped. Reshape the frame to fit the picture.**
  Why (*inferred*): the game picture is the selling point.
  <!-- 2026-12-01: "no black borders"; "don't crop the game tho" -->

## Spacing & layout

- **Every section, the nav and the guide pages sit on the one `wrap` container (80rem). Never give a section its own narrower container. Section headings and copy are left-aligned; only the hero is centered. Guide article text keeps its 42rem reading column inside the container.**
  Why: "so all sections follow order".
  <!-- 2026-11-30: "consolidate container on the whole LP so all sections follow order"; "make nav wider to match the container"; "why container is so narrow"; "left alignment" -->

- **The hero is full-bleed with square corners and no padding around it. Its copy is centered both ways. The nav is the wordmark plus the Download button, with no background, border, pill or links. Under 640px the nav is the centered wordmark only.**
  Why (*inferred*): chrome around the hero distracts from it.
  <!-- 2026-11-30: "remove padding from hero and border radius"; "no need bg"; "and no need border"; "remove from the nav"; "center this copy vertically horizontally"; 2026-12-01: "remove download from nav on mobile, just center the logo on mobile" -->

- **Every padding, margin and gap uses a spacing token from `docs/spacing.md` (`bond`, `item`, `related`, `inset`, `group`, `block`, `region`, `section`), chosen by how closely the two things belong. Never write a clamp, a vh value or an arbitrary size such as `mt-[4.5rem]` for spacing, and never a half step such as `mt-1.5`. Each level out is at least one step larger than the level inside it. The numeric scale (`px-16`) is only for geometry with no relationship. The app replicas drawn in `em` or `cqw` inside the iPad frame are drawing geometry, not spacing.**
  Why: one spacing system for the site and the apps, so every gap says how related two things are.
  <!-- 2026-12-16: tokens defined in src/styles/global.css; section steps 64, 96, 128 at md and lg; the wrap gutter steps 24, 32, 48, 64 -->

## Motion

- **All animation goes through `src/lib/motion.ts` (Motion). Never write `@keyframes`, `animation:` or `transition:` in a component or stylesheet.**
  <!-- 2026-12-01: "use motion for all animations on LP" -->

- **Motion is small and slow enough to be almost unnoticed. Decorative props never move on their own: no entrance, no loop (the Apple Pencil on the iPad frame sits still). A small response to the pointer is allowed (the pencil lifts a hair off its magnets on hover and clicks back).**
  Why: "non distracting".
  <!-- 2026-11-30: "add animation to LP, but keep em minimal non disctracting"; 2026-12-01: "less aggressive tilt, smooth almost unnoticable"; "dont animate apple pencil" (its scroll-in snap); later 2026-12-01: "add small magnetic animation when hover on Apple pencil" -->
  Exception: the "60 on your Mac" line uses `text-sunset`, the GTA 6 sunset as three soft radial lights (not a linear ramp), held still. The footer COUCHJET wordmark stays in ink tones; no colored or animated gradient on it.
  <!-- 2026-12-02: "can we paint footer couchjet with gta 6 animated gradient"; "60 on your Mac. let's paint this with gta 6 gradient also"; "but make not default linear"; later: "undo footer gradient coloring"; "60 on your Mac. keep gradient here" -->

## Copy

- **Feature lists show only the strongest few (the "Only in Couchjet" comparison rows were cut to 4). Never an exhaustive list.**
  Why: the README was "flooeded with features".
  <!-- 2026-11-30: "highlight only the strongest features!"; "can we find the strongest product features and higlight em"; "readme flooeded with features, highlight those which have highest value" -->
