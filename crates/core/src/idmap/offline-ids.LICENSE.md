# offline-ids.tsv

`offline-ids.tsv` is a derived database of the cross references (AniList, MyAnimeList, Kitsu
and AniDB IDs) in the **anime-offline-database** by manami-project:
<https://github.com/manami-project/anime-offline-database>.

The anime-offline-database is made available under the Open Database License v1.0
(<https://opendatacommons.org/licenses/odbl/1-0/>). Any rights in its individual contents
are licensed under the Database Contents License v1.0
(<https://opendatacommons.org/licenses/dbcl/1-0/>).

`offline-ids.tsv` is made available under the same Open Database License v1.0. It keeps only
the entries that name at least two of the four sites, and drops an ID where an upstream
entry lists two IDs of the same site. This copy is mimamori v0.1.0's
(`internal/idmap/offline-ids.tsv`, built by its `gensnapshot`); the header of the file names
the upstream release it was built from. The desktop app embeds it as it is and does not
download newer releases yet.

The rest of this repository is GPL-3.0-or-later; this file and the database it describes
are not.
