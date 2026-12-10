#!/usr/bin/env python3
# CI's report of a nextest run (its junit.xml, the first argument): the failed and flaky tests in
# the run's summary, under the heading the second argument names, and a warning on the pull request
# for each test that passed only on its rerun.
import os, sys, xml.etree.ElementTree as ET

run = ET.parse(sys.argv[1]).getroot()
failed, flaky = [], []
for case in run.iter("testcase"):
    name = f"{case.get('classname').split('::', 1)[-1]} {case.get('name')}"
    # A rerun keeps the first attempt's failure as <flakyFailure>; a test that failed
    # in the end (or passed on the rerun where that counts as failing) has <failure>.
    first = case.find("flakyFailure")
    last = next((e for e in case if e.tag in ("failure", "error")), None)
    if last is not None:
        failed.append((name, (last if first is None else first).get("message")))
    elif first is not None:
        flaky.append((name, first.get("message")))
        print(f"::warning title=Flaky test::{name} failed, then passed on its rerun")
with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as out:
    out.write(f"### Tests on {sys.argv[2]}: {run.get('tests')} run, "
              f"{len(failed)} failed, {len(flaky)} flaky\n")
    for title, cases in (("Failed", failed), ("Failed, then passed on the rerun", flaky)):
        if cases:
            out.write(f"\n{title}:\n\n")
            out.writelines(f"- `{n}`: {m}\n" for n, m in cases)
