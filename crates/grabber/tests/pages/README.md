# The five pages

Each page has a `.txt` file next to it with the files that JDownloader 2 takes from it,
and the group in which Oxihaul puts them. Links without a group in the list are never
offered.

JDownloader itself wasn't run. The lists were written by hand from its source, as of
December 2026 (`HTMLParser.java`) and September 2024 (`LinkCrawler.java` and
`DirectHTTP.java`):

- It reads the page as the server sends it. No script runs.
- It takes every address in an attribute such as `href`, `src` or `data-…`, and every
  whole address in the text, also in scripts and comments.
- Without a plugin for the site, it only keeps links that end in a file type it knows.
  `../grabber.rs` repeats that rule, to check that nothing is missing from the lists.

`site.test` and `other.test` don't exist. The test in a real Firefox replaces them with
the address of a test server.
