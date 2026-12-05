import unittest

from limits import clamp


class ClampTests(unittest.TestCase):
    def test_clamps_outside_the_range(self):
        self.assertEqual(clamp(-2, 0, 5), 0)
        self.assertEqual(clamp(7, 0, 5), 5)

    def test_preserves_values_inside_the_range(self):
        self.assertEqual(clamp(3, 0, 5), 3)
        self.assertEqual(clamp(0, 0, 5), 0)
        self.assertEqual(clamp(5, 0, 5), 5)
