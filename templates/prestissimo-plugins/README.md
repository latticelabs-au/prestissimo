# The Prestissimo plugin list

This repository holds `index.json`, the list of plugins that
[Prestissimo](https://github.com/latticelabs-au/prestissimo) shows in Settings › Plugins ›
Browse plugins and installs with `prestissimo plugin install <id>`, and `held-ids.json`, which
repository holds each id. A workflow writes them every hour. Nobody edits them by hand, and
there is nothing to send here.

## How a plugin gets listed

1. Make the plugin's repository with "Use this template" on
   [latticelabs-au/prestissimo-plugin](https://github.com/latticelabs-au/prestissimo-plugin).
   Only repositories made from that template are listed.
2. Add the topic `prestissimo-plugin` to the repository.
3. Push a tag `v<version>`. The template's release workflow builds the DLL on GitHub's Windows
   runner, attests how it was built, and publishes `manifest.toml` and the DLL as a release.

Within the hour, the index workflow lists it. Each hour it reads every repository with the
topic, and lists one when:

- it was made from the template, and is not archived;
- its latest release has `manifest.toml` and the DLL;
- the manifest has an id Prestissimo takes, a name, a version, an author, a description,
  `api = 1`, the repository's own address as `repository`, and the version the tag names;
- the manifest keeps none of the template's placeholders: the id `example`, the author
  `your-github-name`, the description "Say in one line what your plugin does";
- the DLL has an attestation that the repository's own workflow built it from that tag, on
  GitHub's runners. A DLL uploaded by hand, or built elsewhere, is not listed;
- no other repository holds its id.

The workflow's log says why each repository it left out was left out. A PC keeps the list it
fetched for up to a day, so a plugin just listed can take that long to show there.

When GitHub fails a call (a rate limit, a server error), the repository keeps its entry as the
last list had it, so no plugin drops out of the list for an hour, and its log line says so.
When the search itself fails, or comes back incomplete, the run stops and commits nothing.
GitHub turns off a public repository's schedule after 60 days without a commit, so once the last
commit is 30 days old, the workflow commits the list anew even when nothing changed.

## One id per plugin

A plugin's id is its folder's name and `prestissimo <id>`, so one id belongs to one plugin. A
repository holds an id once a release of it is listed, and keeps it for good: archived,
deleted, renamed (GitHub's id for the repository does not change) or left out later, it still
holds it, and another repository with that id is left out. When two repositories that pass every
check name an id nobody holds, the one made earlier gets it. A repository that never had a
plugin listed holds nothing, so an id cannot be taken by a release that is never listed.

`held-ids.json` records it:

```json
[
  { "id": "recent", "repo_id": 123456789, "repository": "alice/prestissimo-recent" }
]
```

So an id never moves from one plugin to another. Prestissimo holds to the same rule on its side:
a plugin updates only from the repository it was installed from, and the list's plugin with the
same id from another repository is never an update for it. It knows the repository by GitHub's
number for it (`repo_id` in `index.json`), so a plugin whose repository was renamed still
updates from its entry under the new address.

## index.json

```json
{
  "version": 1,
  "generated": "2027-01-02T09:17:00Z",
  "plugins": [
    {
      "id": "recent",
      "name": "Recently played",
      "author": "alice",
      "description": "Lists what you played, newest first",
      "repository": "https://github.com/alice/prestissimo-recent",
      "repo_id": 123456789,
      "version": "1.0.0",
      "api": 1,
      "manifest": "https://github.com/alice/prestissimo-recent/releases/download/v1.0.0/manifest.toml",
      "dll": "https://github.com/alice/prestissimo-recent/releases/download/v1.0.0/recent.dll",
      "sha256": "4b4eabafc0b32739f0db5c15c7f8ec7cd82122440359d96dd35471dbfa2bb4ac"
    }
  ]
}
```

- `version` is the list's format. Prestissimo refuses a list of a version it does not know.
- `generated` is when the workflow made it, in UTC.
- Each plugin has its manifest's `id`, `name`, `author`, `description`, `version` and `api`, its
  `repository` with GitHub's number for it (`repo_id`, which a rename keeps), and its latest
  release's `manifest` and `dll` addresses with the DLL's `sha256`. Prestissimo installs a DLL
  only when its SHA-256 is the one here. Plugins are sorted by id.

Prestissimo reads only this file, from `raw.githubusercontent.com`, never GitHub's API, so its
users never meet GitHub's rate limits. It fetches the list when the marketplace opens or a
command needs it, and keeps it for a day.

## Checking the script

`scripts/build-index.sh` is bash, with `gh`, `jq` and `sha256sum`. Its dry run needs no network:

```bash
bash test/dry-run.sh
```

It runs the script with `test/gh-stub.sh` in place of `gh`, which answers from `test/fixture`,
hour after hour:

1. The first list must be `test/expected-index.json` (all but its time), and each repository
   left out must say why: not from the template, archived, no attestation, API 2, a tag that is
   not the version, an id held, a manifest naming another repository, no description, and each
   of the template's placeholders (the id, the author, the description).
2. The holder of an id archived: its plugin leaves the list, and its id stays held.
3. GitHub failing each call for a listed repository in turn: its entry stays as it was.
4. The search failing, or incomplete: the run stops and writes nothing.
