- Godot: `node.rename`, `node.reparent` and `node.remove` go through once the scripts that name the
  node have the new path. Before, they were still refused. Nodes that a script names through another
  one, as in `box.get_node("Title")`, are found too.
- Godot: `script.write` can change a script that declares a `class_name`. Before, it was always
  rejected.
