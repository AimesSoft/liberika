// A two-row mask with padding, ending exactly at the heap boundary.
export function mockSubtitleImage() {
  return {
    HEAPU8: Uint8Array.of(0, 1, 2, 3, 255, 255, 4, 5, 6),
    _erika_image_width: () => 3,
    _erika_image_height: () => 2,
    _erika_image_stride: () => 5,
    _erika_image_data: () => 1,
    _erika_image_x: () => -2,
    _erika_image_y: () => 10,
    _erika_image_color: () => 0xff008000,
    _erika_image_next: () => 0,
  };
}
