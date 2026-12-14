#!/usr/bin/env python3
"""Packaging regression tests. Fake import tables exercise the resolver; these
do not substitute for building or running a real Windows PE executable."""
import importlib.util
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("qt_package", Path(__file__).with_name("package-qt-windows.py"))
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


class PackageTest(unittest.TestCase):
    def setUp(self):
        self.temp = TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        base = Path(self.temp.name)
        self.root, self.qt, self.sysroot = base / "output", base / "qt", base / "sysroot"
        for p in (self.root, self.qt / "qml" / "QtQuick", self.qt / "plugins" / "platforms",
                  self.qt / "bin", self.sysroot / "bin"):
            p.mkdir(parents=True)
        for p in (self.root / "TheMatrix-Qt.exe", self.root / "thematrix_ffi.dll",
                  self.qt / "qml" / "QtQuick" / "qtquick2plugin.dll",
                  self.qt / "plugins" / "platforms" / "qwindows.dll",
                  self.qt / "bin" / "Qt6Core.dll",
                  self.sysroot / "bin" / "libwinpthread-1.dll"):
            p.write_bytes(b"fixture")
        self.args = SimpleNamespace(package=self.root, qt=self.qt, sysroot=self.sysroot,
                                    objdump="objdump", compiler="gcc")
        self.imports = {
            "TheMatrix-Qt.exe": ["Qt6Core.dll", "thematrix_ffi.dll", "KERNEL32.dll"],
            "Qt6Core.dll": ["libwinpthread-1.dll", "api-ms-win-core-synch-l1-2-0.dll"],
            "qwindows.dll": ["USER32.dll", "Qt6Core.dll"],
            "qtquick2plugin.dll": ["Qt6Core.dll"],
        }
        self.invalid = set()

    def output(self, command, **kwargs):
        if command[0] == "gcc":
            return command[1].split("=", 1)[1] + "\n"
        name = Path(command[2]).name
        if command[1] == "-f":
            return "file format elf64-x86-64" if name in self.invalid else "file format pei-x86-64"
        return "\n".join("DLL Name: " + dep for dep in self.imports.get(name, []))

    def test_transitive_runtime_and_standard_directories(self):
        with patch.object(module.subprocess, "check_output", side_effect=self.output):
            module.package(self.args)
        for name in ("Qt6Core.dll", "libwinpthread-1.dll", "qt.conf",
                     "plugins/platforms/qwindows.dll", "qml/QtQuick/qtquick2plugin.dll"):
            self.assertTrue((self.root / name).is_file(), name)

    def test_unresolved_non_system_dependency_is_fatal(self):
        self.imports["qtquick2plugin.dll"] += ["missing-runtime.dll"]
        with patch.object(module.subprocess, "check_output", side_effect=self.output):
            with self.assertRaisesRegex(SystemExit, "Unresolved DLL missing-runtime.dll"):
                module.package(self.args)

    def test_standalone_rejects_external_runtime(self):
        exe = self.root / "TheMatrix-Qt.exe"
        with patch.object(module.subprocess, "check_output", side_effect=self.output):
            with self.assertRaisesRegex(SystemExit, "non-system DLLs"):
                module.verify_standalone(exe, "objdump")

    def test_standalone_accepts_system_imports_only(self):
        self.imports["TheMatrix-Qt.exe"] = ["KERNEL32.dll", "api-ms-win-core-synch-l1-2-0.dll"]
        with patch.object(module.subprocess, "check_output", side_effect=self.output):
            module.verify_standalone(self.root / "TheMatrix-Qt.exe", "objdump")

    def test_reject_host_library(self):
        self.invalid.add("Qt6Core.dll")
        with patch.object(module.subprocess, "check_output", side_effect=self.output):
            with self.assertRaisesRegex(SystemExit, "Not a Windows x86-64 PE image"):
                module.package(self.args)


if __name__ == "__main__":
    unittest.main()
