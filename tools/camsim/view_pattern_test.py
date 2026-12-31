import tempfile
import unittest
from pathlib import Path

import view_pattern as pattern


class Strip(unittest.TestCase):
    def test_saved_picture(self):
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "frame.pgm"
            p.write_bytes(b"P5\n640 360\n255\n" + pattern.raster(149, bytes(6144)))
            self.assertEqual(pattern.screen(p), [149])

    def test_stop_start_period(self):
        self.assertEqual(pattern.x_at(55, 2), pattern.x_at(90, 2))
        self.assertEqual(pattern.x_at(160, 1), pattern.x_at(0, 1))
        with self.assertRaises(ValueError):
            pattern.read_strip(bytes(640 * 360), 640, 360)


if __name__ == "__main__":
    unittest.main()
