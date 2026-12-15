# Prestissimo plugin exception

Prestissimo is free software under the GNU Affero General Public License version 3
(AGPL-3.0-only, see LICENSE). This file gives one additional permission, under section 7 of that
licence.

## Additional permission under GNU AGPL version 3 section 7

As a special exception, the copyright holders of Prestissimo give you permission to combine Prestissimo with a plugin, and to distribute that plugin under terms of your choice, provided that the plugin communicates with Prestissimo only through the plugin interface defined by the `prestissimo-plugin` crate (the `Plugin` trait, the `export!` macro and the functions it exports, and the host functions it calls). This exception applies to the plugin and not to Prestissimo: Prestissimo itself, and any modified version of it, remains under the GNU Affero General Public License version 3.

## What it means in practice

- You may write a plugin and publish it under any licence you like, closed source included.
- The `prestissimo-plugin` crate (`crates/plugin`), which a plugin builds against, is under the
  MIT licence (`crates/plugin/LICENSE`), so depending on it puts no conditions on your plugin
  beyond that licence's notice.
- The plugin interface is what `prestissimo-plugin` defines: the `Plugin` trait, the `export!`
  macro with the two functions it exports (`prestissimo_plugin_api` and
  `prestissimo_plugin_start`), and the host functions a plugin calls through its `Host`.
  docs/plugins.md describes it.
- Prestissimo itself, and any changed copy of it, stays under the AGPL. The permission is for
  plugins, not for changes to Prestissimo.
