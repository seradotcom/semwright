- Blender driver: bring whole models and recorded movements in from `.glb`, `.fbx`, `.obj`, `.ply`,
  `.stl` and `.bvh` files, with the skeletons, shape keys and animations they have, and the materials
  of `.glb` and `.fbx`.
- Blender driver: build a skeleton and bind meshes to it in one call each, give a mesh several
  materials, and write or read weights, shape keys and attributes of a whole mesh with NumPy files.
- Blender driver: write, bake, retarget and measure a whole movement in one call, including bones,
  shape keys, constraints, cameras and lights, and keep the result of cloth and other simulations.
- Blender driver: render a range of frames as pictures and join them into an `.mp4` or `.webm`. Long
  commands report their progress, can be cancelled, and put back what they changed.
- Blender GLB export: shape-key animations no longer stop the export, and `active_only` exports body and
  face together in one animation.
