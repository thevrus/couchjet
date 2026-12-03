import poster from "../assets/poster.jpg";

/** One set of options for every use of the poster, so the <head> preload (PosterPreload) and the <Image> srcsets name the same files. */
export const posterImage = {
  src: poster,
  widths: [828, 1280, 1654],
  format: "avif" as const,
  quality: 50,
};
