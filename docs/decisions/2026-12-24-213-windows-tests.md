# The tests run on Windows (#213)

All tests are built for Windows and run under Wine by `scripts/test-windows.sh`, on a developer's machine. CI stays as it is until the repo moves to GitHub, which has real Windows runners.

What the first run found:

- A second start did not find the first: Windows answers "access denied" where Unix says "address in use". `single::claim` treats both alike, and asks a running start first.
- A torrent with a file named `C:x` would have written outside the save folder. On Windows a torrent with a name Windows cannot hold is refused.
- Feeds nested up to 10,000 deep overflowed the stack there; the limit is 1,000.

Not covered on Windows: cases whose file names it cannot hold, unreadable folders (it has no modes), and hard links, which the app does not look for there.
