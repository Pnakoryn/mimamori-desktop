# Security policy

## Reporting a vulnerability

Please report vulnerabilities privately through GitHub:
[Report a vulnerability](https://github.com/Pnakoryn/mimamori-desktop/security/advisories/new)
(the repository's **Security** tab, **Report a vulnerability**). Do not open a public issue.

Include what is affected (version or commit), how to reproduce it, and what an attacker gains.
Fixes are released as a new version, and the advisory is published once the release is out.

## Supported versions

Only the latest release gets security fixes.

## Scope

In scope, among others:

- anything an uploader, a torrent peer or a website controls (release titles, file names, torrent
  data, answers of AniList and the release sites) that reaches the file system, the player's
  command line or the browser as anything other than data;
- the AniList login: the loopback page and the stored token.

Out of scope: attacks that need a program already running as the user, or write access to the
app's folders.
