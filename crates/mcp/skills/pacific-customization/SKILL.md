---
name: pacific-customization
description: Inspect and customize themes, templates and plugins.
---

# Customizing Pacific

Start with `describe_app` or `describe_elements` when you need the supported interface. Check the schema and identify the existing item before changing it.

- For colors and appearance use `list_themes` and `get_theme`. Use `create_theme` for a separate variant, `update_theme` for an intended revision and `use_theme` to apply it.
- For reusable layouts inspect `list_templates`, then use `create_template`, `use_template` and `template_status` as needed.
- For extensions inspect `list_plugins` and `plugin_status`. Check the supported API and requested scope before `create_plugin` or `update_plugin`.

Keep existing user customizations intact. Verify the active result and give the person the item name and how to switch back.
