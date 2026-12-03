import { abs } from "../config";
import { getGuides, guidePath } from "../lib/guides";

// Built from the guides collection, so a new guide is listed the day it ships.
export async function GET() {
  const guides = await getGuides();
  const body = `# Couchjet

> Couchjet is a free, open-source PS5 Remote Play client for Mac, iPad and Android. These guides are written by the Couchjet team. Each states what we measured ourselves and what we have not tested.

## Guides

${guides.map((g) => `- [${g.data.h1}](${abs(guidePath(g.id))}): ${g.data.description}`).join("\n")}

## Download

- [Install Couchjet](${abs("/install")}): Mac, iPad, Android phone and Android TV
- [Source code](https://github.com/thevrus/couchjet): GNU AGPL-3.0
`;
  return new Response(body, { headers: { "Content-Type": "text/plain; charset=utf-8" } });
}
