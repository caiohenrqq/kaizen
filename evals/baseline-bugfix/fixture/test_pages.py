import unittest

from pages import inclusive_count


class PageTests(unittest.TestCase):
    def test_counts_both_endpoints(self):
        self.assertEqual(inclusive_count(2, 4), 3)
        self.assertEqual(inclusive_count(5, 5), 1)
        self.assertEqual(inclusive_count(5, 3), 0)
