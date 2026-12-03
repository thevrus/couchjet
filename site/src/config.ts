/** Set when the first release is published. While null the page says "coming soon". */
export const sourceUrl = "https://github.com/thevrus/couchjet";
export const downloadUrl: string | null = "/install";
/** Direct links to the newest build. The release workflow gives each file a fixed name, so
 * releases/latest/download/<name> always serves the newest one. */
const latest = `${sourceUrl}/releases/latest/download`;
export const files = {
  mac: `${latest}/Couchjet-mac.zip`,
  apk: `${latest}/Couchjet.apk`,
  /** The AltStore / SideStore source the release workflow publishes on gh-pages. */
  altstore: "https://thevrus.github.io/couchjet/altstore.json",
};
/** The Mac app through Homebrew, one command per line. */
export const brewInstall = "brew tap thevrus/tap\nbrew trust --cask thevrus/tap/couchjet\nbrew install --cask couchjet";
/** One link per platform. Mac and Android go to their thank-you page, which starts the download and shows the steps after it.
 * iPad and Android TV have no file, so they go to their section of /install.
 * null shows "Soon" in the download menu. */
export const downloads: { name: string; url: string | null }[] = [
  { name: "Mac", url: "/install/mac" },
  { name: "iPad", url: "/install#ipad" },
  { name: "Android phone", url: "/install/android" },
  { name: "Android TV", url: "/install#android-tv" },
];

/** The site's public origin, no trailing slash. Set by `site` in astro.config.mjs (PUBLIC_SITE_URL overrides it for preview builds). */
export const siteUrl: string = import.meta.env.SITE.replace(/\/$/, "");
/** Absolute URL for a site path. "/" gives the bare origin. */
export const abs = (path: string) => `${siteUrl}${path === "/" ? "" : path}`;
