- Governed code tools work for any application. The `governed_blender` setting becomes a list of
  `[[governed]]` profiles, and the commands become `governed.propose`, `governed.apply`,
  `governed.adopt` and `governed.discard`, which take a `profile` and a `document` and require the
  `governed` capability. A profile names its code tool, document suffix, shadow and frozen
  directories and, optionally, a `driver.` adapter that plans typed changes. Without an adapter a
  changed document is offered as one whole-document adoption with its digest and size before and
  after. Profiles cannot share a folder on disk, a document inside a governed folder is refused,
  and a plan with no changes cannot be adopted. `governed.propose` passes on the adapter's
  `not_observed` list, and `governed.apply` passes on `changed_on_save` when the saved file reads
  differently. See [Governed code tools](docs/mcp-federation.md#governed-code-tools).
