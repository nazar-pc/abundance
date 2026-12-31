---
name: abundance-book
description: >-
  How to write and maintain the book of the `abundance` repository (`website/book/src/`): what belongs on a page, voice
  and wording, terminology, links, formulas, d2 diagrams, and how to build and check it. Use when adding, changing or
  reviewing any page of the book, and when a change to the code means that a page has to be updated.
---

# Writing the book

The book explains the design of the protocol and of the execution environment to engineers who want to understand it
completely without reading the code. `CONTRIBUTING.md` says when the book has to be updated. Most rules below come from
maintainer's corrections of earlier pages, so they are about mistakes that are easy to make again. The existing pages
are the reference for tone and depth, read the ones next to the page you work on first.

## What a page contains

- Describe the protocol as designed, in the present tense, as facts. Nothing on a page says what is or isn't
  implemented, not even in a box. Values are labelled "planned" if they are different on development chains, and
  "currently" if they may still change.
- Decided but not implemented parts are described like everything else. Undecided parts are not mentioned in visible
  text. Put `<!-- TODO: describe ... once it is decided -->` where the description will go. Never fill a gap with a rule
  that seems plausible, ask instead.
- The code is the source of truth, then its rustdoc. Check every claim against the code, including numbers, orders of
  leaves and which side of a boundary is included. Posts by nazar-pc in `website/main/content/blog/` show intent, which
  may have changed since. Posts by adlrocha were exploratory and mostly didn't make it into the design.
- If the code does something else than what a page should say, report it. The page describes the intent, and the code is
  fixed or gets a `TODO` (see `CONTRIBUTING.md`). Don't describe an implementation quirk as if it was a design decision.
- Leave out implementation choices that aren't rules of the protocol, such as which of several solutions a node uses.
  Implementation notes at the end of a page name modules and explain optimizations briefly.
- Parts that can still change completely, like networking and sync, are described by what is stored and how it is
  checked, not by how it travels.
- Subspace and Chia are mentioned in short "From Subspace" or "From Chia" boxes: what was taken over, what changed and
  why. A page is never written as a comparison with them. Check claims about Subspace against its code.
- Single-chain chapters describe the beacon chain. What changes with shards is one short "With shards" box that links to
  the Sharding chapter.

## Explaining things

- Start with the problem that a mechanism solves, then how it works. The first paragraph of a page or section is not the
  place for how something is hashed.
- Explain why, not only what. A limit or a constant without a reason raises a question for every reader.
- Describe an algorithm in its simplest correct form first, step by step, such that someone could implement it from the
  page. Optimizations follow separately.
- Get cause and effect the right way around. An s-bucket index has 16 bits, so records are extended to \\( 2^{16} \\)
  chunks, not the other way.
- Say each thing once, in the place it belongs, and link to it from elsewhere. Pages don't have to stand on their own,
  and copies of an argument drift apart until they contradict each other. Repeating a point in other words is the
  most common reason for a page being called boring. Delete sentences that follow from the previous one or say what any
  reader knows.
- One example is better than an exhaustive list, which gets out of sync with the code.
- Show the arithmetic behind numbers. Quote probabilities and sizes only from the code, tests or a computation on the
  page. Avoid numbers that depend on hardware. Where the cost itself is the point, such as for a signature scheme, name
  the hardware.
- When numbers were chosen with a model or a simulation, keep inputs, steps and results in a collapsed
  `<details><summary>...</summary>` section after the result, so that the reasoning isn't lost and doesn't distract. Say
  what the numbers assume where they are used, two pages with different assumptions look contradictory.

## Wording

- Short, simple sentences with one idea each. If a sentence needs a second reading, rewrite it. A term three times in
  one sentence is a sign of that.
- Use names from the code, in full. No invented abbreviations. Single letters only for `n` as a block number and `s` as
  a slot, or in formulas that define them.
- "Confirmed", never "final" or "finalized". "Higher quality" for a solution with a smaller distance, never "better".
  Segments and child shard blocks are "included" in blocks, never "listed" or "due".
- Plots and sectors are farmed. Blocks are produced on chains and shards, which are not farmed.
- Nodes follow chains, extend them and produce blocks. A farm only stores, audits and proves, and seals blocks. Farmers
  manage farms and connect to nodes.
- A farm's shard is "assigned" or "derived", not "drawn". The beacon chain orders the history of individual shards into
  global history, it doesn't "put it in one order".
- Name the kind of a header wherever more than one could be meant: block header, segment header, super segment header,
  piece header. "Segment" alone only where recorded and archived history segments don't have to be told apart.
- The beacon chain is a shard too. Write "intermediate and leaf shards" or "other shards" when it is excluded.
- "Proof-of-Time", "Proof-of-Space", "Proof-of-Archival-Storage", also in titles. Subspace is the protocol, Autonomys
  Network is a network that uses it.
- "Root" and "proof" for Merkle trees, not "commitment" and "witness". "Commitment" is reserved for farm commitments.
- "Block number" means the height only. A position relative to the best block is a `block_offset`, a position among
  forks at the same block number a `fork_offset`.
- New terms go into `Consensus/Glossary.md`. Chapters have no lists of terms of their own.

## Files, links and formatting

- A file is named like its title with underscores (`Farm_identity_and_seal_keys.md`), and pages of a chapter are in a
  directory named like the chapter. Every page is in `SUMMARY.md`.
- Lines are at most 120 characters, tables and link definitions excepted. Tables are padded so that columns align.
- Links are reference links whose label is the text itself: `[Sharding]` with `[Sharding]: Sharding.md`. Definitions
  follow the paragraph or list that uses them. Relative links include `.md`, so that they work on GitHub. Links to a
  section of the same page can be inline.
- Types and functions link to rustdoc: `/rust-docs/<crate>/<path>/struct.Name.html`. Check that the item exists there,
  nothing else does.
- External links to files on GitHub are permalinks. Subspace documentation is linked on its official website.
- Don't break a line inside of a link label, a formula or inline code.
- MathJax for powers and short formulas (`\\( 2^{16} \\)`), a code block for anything longer, with names from the code
  and each definition short enough for the width of a page. `%` disappears in MathJax, write it outside of the formula.

## Diagrams

- d2 in a fenced block that starts with `...@src/prelude`, which sets the theme and the layout engine (tala).
- Diagrams are kept simple so that they are easy to maintain: no explicit positions, font sizes, colors or gaps unless
  the diagram is unreadable without them. Try the defaults first, including the direction. Never use images or
  hand-written SVG.
- A diagram has to add something. If the text or a small table says the same, leave it out.
- The width of a page is small, so a wide diagram gets tiny text. Arrange a long chain in rows that go back and forth:

  ```d2
  ...@src/prelude

  grid-rows: 2
  *.width: 200

  first; second; third
  sixth; fifth; fourth

  first -> second -> third
  third -> fourth
  fourth -> fifth -> sixth
  ```

  Shapes are declared row by row, and the same width for all of them keeps the arrow between rows vertical.
- Arrows don't cross, start at the edges of shapes, and point in the direction the text describes. If the main shape is
  a chain of blocks, it stays a straight line and other arrows go around it.
- Labels on arrows in grids overlap with shapes, prefer steps in the text below the diagram.
- Always look at the rendered result, layout engines surprise.

## Building and checking

`.github/workflows/gh-pages.yml` has the versions of `mdbook`, `d2` and `mdbook-d2` that build the published book:

```bash
mdbook build website/book --dest-dir /tmp/book
```

Then check what the build doesn't:

- reference links without a definition, which are rendered as text in brackets;
- anchors of headings that were renamed, also on other pages that link to them;
- code blocks and formulas that are wider than the page;
- the same fact on other pages. A changed constant or rule is usually mentioned on several, search for its name and for
  its value, including values derived from it such as durations.
- `Parameters.md` and `Glossary.md`.

When a chapter is added, remove what it covers from the other skills, and link the page from there instead.
