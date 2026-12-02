import { abs } from "../config";
import { getGuides, guidePath } from "../lib/guides";

export async function GET() {
  const paths = ["/", "/install", "/guides", ...(await getGuides()).map((g) => guidePath(g.id))];
  const body = `<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n${paths
    .map((p) => `  <url><loc>${abs(p)}</loc></url>`)
    .join("\n")}\n</urlset>\n`;
  return new Response(body, { headers: { "Content-Type": "application/xml" } });
}
