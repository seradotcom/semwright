- On Windows, `pointer.click` is refused when the pointer is not where the same session left it, and
  when it would need a question on the card, because the person's mouse moves the pointer. Use
  `pointer.click_at`, which carries its position.
