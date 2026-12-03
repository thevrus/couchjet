import { abs, siteUrl, sourceUrl } from "../config";
import { faqItems } from "./faq";

export type Crumb = { name: string; path?: string };

// Google's Rich Results Test rejects a bare day and asks for a zone. Content only
// records the day, so it is pinned to UTC midnight.
const dateTime = (day: string) => (/^\d{4}-\d{2}-\d{2}$/.test(day) ? `${day}T00:00:00Z` : day);

const publisher = {
  "@type": "Organization",
  name: "Couchjet",
  url: siteUrl,
  logo: abs("/favicon.svg"),
  sameAs: [sourceUrl],
};

export function articleSchema(p: {
  headline: string;
  description: string;
  path: string;
  published: string;
  modified: string;
  author?: { name: string; url?: string };
}): object {
  return {
    "@context": "https://schema.org",
    "@type": "Article",
    headline: p.headline,
    description: p.description,
    image: abs("/og/og.jpg"),
    datePublished: dateTime(p.published),
    dateModified: dateTime(p.modified),
    author: p.author ? { "@type": "Person", ...p.author } : { ...publisher },
    publisher,
    mainEntityOfPage: { "@type": "WebPage", "@id": abs(p.path) },
  };
}

export function breadcrumbSchema(items: Crumb[]): object {
  return {
    "@context": "https://schema.org",
    "@type": "BreadcrumbList",
    itemListElement: items.map((it, i) => ({
      "@type": "ListItem",
      position: i + 1,
      name: it.name,
      ...(it.path ? { item: abs(it.path) } : {}),
    })),
  };
}

/** Month and year, as the byline prints it. */
export const formatLastUpdated = (day: string) =>
  new Date(`${day}T00:00:00Z`).toLocaleDateString("en-US", { month: "long", year: "numeric", timeZone: "UTC" });

const stripTags = (html: string) => html.replace(/<[^>]+>/g, "");

export const softwareSchema = (): object => ({
  "@context": "https://schema.org",
  "@type": "SoftwareApplication",
  name: "Couchjet",
  applicationCategory: "GameApplication",
  operatingSystem: "macOS 26 or later",
  description:
    "A free, open-source Remote Play app for the PS5. Streams your own console over home Wi-Fi to a Mac, iPad, Android phone or Android TV.",
  offers: { "@type": "Offer", price: "0", priceCurrency: "USD" },
});

export const faqSchema = (): object => ({
  "@context": "https://schema.org",
  "@type": "FAQPage",
  mainEntity: faqItems.map((i) => ({
    "@type": "Question",
    name: i.q,
    acceptedAnswer: { "@type": "Answer", text: stripTags(i.a) },
  })),
});
