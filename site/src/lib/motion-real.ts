// The real Motion entry, split out so `motion.ts` can lazy-load it by name
// (a namespace `import("motion")` would bundle all of framer-motion).
export { animate, hover, inView, press, scroll } from "motion";
