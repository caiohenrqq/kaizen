import unittest

from labels import card_label, menu_label


class LabelTests(unittest.TestCase):
    def test_normalizes_labels(self):
        self.assertEqual(card_label("  NEWS "), "card: news")
        self.assertEqual(menu_label("  NEWS "), "menu: news")

    def test_defaults_blank_labels(self):
        self.assertEqual(card_label(" "), "card: untitled")
        self.assertEqual(menu_label(""), "menu: untitled")
