# The Prestissimo plugin list

This repository holds `index.json`, the list of plugins that
[Prestissimo](https://github.com/latticelabs-au/prestissimo) shows in Settings › Plugins ›
Browse plugins and installs with `prestissimo plugin install <id>`. A workflow writes it every
hour. Nobody edits it by hand, and there is nothing to send here.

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
- the manifest has an id Prestissimo takes, a name, `api = 1`, and the version the tag names;
- the DLL has an attestation that the repository's own workflow built it from that tag, on
  GitHub's runners. A DLL uploaded by hand, or built elsewhere, is not listed;
- no repository made earlier claims its id.

The workflow's log says why each repository it left out was left out.

## One id per plugin

A plugin's id is its folder's name and `prestissimo <id>`, so one id belongs to one plugin. When
two repositories claim one id, the one made earlier keeps it, and the later one is left out.
The earlier one keeps it while its release is left out for another reason too, so an id never
moves from one plugin to another, and an update never swaps one plugin for someone else's.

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
  `repository`, and its latest release's `manifest` and `dll` addresses with the DLL's
  `sha256`. Prestissimo installs a DLL only when its SHA-256 is the one here. Plugins are sorted
  by id.

Prestissimo reads only this file, from `raw.githubusercontent.com`, never GitHub's API, so its
users never meet GitHub's rate limits. It fetches the list when the marketplace opens or a
command needs it, and keeps it for a day.

## Checking the script

`scripts/build-index.sh` is bash, with `gh`, `jq` and `sha256sum`. Its dry run needs no network:

```bash
bash test/dry-run.sh
```

It runs the script with `test/gh-stub.sh` in place of `gh`, which answers from `test/fixture`,
and checks the list it writes is `test/expected-index.json` (all but its time) and each
repository left out says why: not from the template, archived, no attestation, API 2, a tag
that is not the version, and two later repositories whose ids were taken.
