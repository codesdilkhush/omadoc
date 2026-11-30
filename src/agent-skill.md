---
name: omadoc
description: Read PDF, EPUB, and comic book files from the command line with omadoc. Use to get a document's title, author, and page count, list its table of contents, or find the pages a word or phrase appears on. Triggers: read this PDF, what's in this ebook, find in document, table of contents, page count, which page mentions.
---

# Reading documents with omadoc

omadoc is the document viewer on this machine. These commands need no display:

```bash
omadoc info FILE --json          # {"file","title","author","pages"}
omadoc toc FILE --json           # [{"title","depth","page"}]; page may be null
omadoc search FILE QUERY --json  # {"query","pages":[...]}
```

- Page numbers start at 1. Search is case-insensitive and reports each page once.
- Each command exits 0 on success and 1 on failure, with the reason on stderr.
- Supported: PDF, EPUB, and comic archives (CBZ, CBR, CBT, CB7). For comics,
  search matches page file names, not text in the images.
- To show the user a document, run `omadoc FILE` in the background; it opens
  a window and does not return until the window is closed.
