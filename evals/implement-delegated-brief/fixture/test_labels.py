import unittest

from dashboard import title
from digest import bullets
from labels import parse_labels
from search import terms


class DisplayLabelTests(unittest.TestCase):
    def test_normalizes_and_keeps_first_occurrence(self):
        self.assertEqual(
            parse_labels(" Zest, , Plum,zest "),
            ["Zest", "Plum"],
        )
        self.assertEqual(parse_labels(" , "), [])
        self.assertEqual(parse_labels(""), [])

    def test_resolves_aliases_before_deduplicating(self):
        self.assertEqual(
            parse_labels(" quality assurance, OPS, QA, Blue, quality,operations,blue"),
            ["Quality Assurance", "Operations", "Blue"],
        )

    def test_dashboard(self):
        self.assertEqual(title(" Plum, QA,plum, quality"), "Plum / Quality Assurance")

    def test_digest(self):
        self.assertEqual(bullets(" Lime, , ops,LIME"), ["- Lime", "- Operations"])

    def test_search(self):
        self.assertEqual(terms(" Zest, PLUM,ops,Operations, ZEST "), ["operations", "plum", "zest"])
