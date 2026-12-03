import { abs } from "../config";
import { getGuides, guidePath } from "../lib/guides";

// <lastmod> only where the day is known: each guide's `modified` (the day its facts were
// last checked), and the guides list takes the newest of those. Google ignores lastmod it
// finds unreliable, so the home and install pages leave it out rather than guess.
export async function GET() {
  const guides = await getGuides();
  const newest = guides.map((g) => g.data.modified).sort().at(-1);
  const urls: { path: string; lastmod?: string }[] = [
    { path: "/" },
    { path: "/install" },
    { path: "/guides", lastmod: newest },
    ...guides.map((g) => ({ path: guidePath(g.id), lastmod: g.data.modified })),
  ];
  const body = `<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n${urls
    .map((u) => `  <url><loc>${abs(u.path)}</loc>${u.lastmod ? `<lastmod>${u.lastmod}</lastmod>` : ""}</url>`)
    .join("\n")}\n</urlset>\n`;
  return new Response(body, { headers: { "Content-Type": "application/xml" } });
}
