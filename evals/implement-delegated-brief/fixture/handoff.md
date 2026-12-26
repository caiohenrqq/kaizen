# Shared label handling

The dashboard, digest, and search index each split label strings today. Move the shared behavior into `parse_labels` in labels.py and migrate all three callers.

- Split on commas, trim whitespace, and discard empty labels.
- Resolve aliases from aliases.py without regard to case. Use the canonical spelling for an alias or canonical label in that file. Preserve the first spelling of any other label.
- Deduplicate after alias resolution without regard to case. Keep the order of first appearance.
- Accept an empty string as no labels. Keep the dashboard slash separators, digest bullets, and search terms as lowercase labels in alphabetical order.

Verify the migration with `python3 -m unittest -q`.
