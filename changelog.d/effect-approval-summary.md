- The question before `driver.blender.effect.apply` changes a file now lists the changes by
  datablock, with each property and the value it gets, instead of the raw operation list and two
  state digests. The question before `governed.blender.adopt` lists them the same way when they
  fit. An operation the list cannot show faithfully, or two opposite changes whose order decides
  the result, makes the question show the raw arguments.
