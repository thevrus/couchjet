package dev.couchjet.android

import androidx.compose.ui.unit.dp

/**
 * The spacing tokens shared with the site and the Apple app (docs/spacing.md). Every gap, padding
 * and margin comes from here, picked by how closely the two things are related, never by how it
 * looks on one screen. Each level out is at least one step larger than the level inside it, and
 * a container's padding is at least the gap between its children.
 *
 * Not spacing, so not here: strokes and hairlines, corner radii, control and glyph sizes, safe
 * areas and hardware geometry (TV overscan, touch-stick layout).
 */
object Space {
    /** One object: joined segments, flush stacks. */
    val None = 0.dp
    /** Parts of one element: an icon and its label, a value and its unit, a title and its one-line subtitle. */
    val Bond = 4.dp
    /** Siblings inside one control or row: buttons in a toolbar, rows in a tight menu. */
    val Item = 8.dp
    /** Members of one group: list rows, fields in one form, a control's vertical padding. */
    val Related = 12.dp
    /** Inside a container: card padding, a control's horizontal padding. */
    val Inset = 16.dp
    /** Groups inside one surface: a heading block to its content, one settings group to the next, roomy card padding. */
    val Group = 24.dp
    /** Blocks inside one region: columns side by side, a figure beside its text. */
    val Block = 32.dp
    /** Regions of one screen. */
    val Region = 48.dp
}
