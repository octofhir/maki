# maki-site

In-memory rendering for FHIR implementation guide pages. The publisher supplies a map of template sources, a shared site value, page metadata and pre-rendered resource fragments. Includes only look up registered names. No Jekyll plugins, Ruby, Ant tasks or filesystem loaders run in this crate.

The first target is the English R4 layout in hl7.fhir.template 2.2.0, including its base templates. The renderer handles the Liquid blocks, lookups, include arguments, whitespace control and common filters used by this family. Markdown uses pulldown-cmark with selected Kramdown attributes and heading anchors. It supports only a subset of Liquid and Kramdown. Unrecognized filters currently pass through the input value. Unknown block tags and missing includes fail rendering.

Use trusted templates and authored content. Raw HTML, scripts, and pre-rendered fragments pass through to the resulting document. Escape untrusted data for its HTML context before supplying fragments.
