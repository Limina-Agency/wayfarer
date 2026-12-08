"""Where the plugin finds the Wayfarer library and the default package."""

from qgis.gui import QgsFileWidget
from qgis.PyQt.QtWidgets import (
    QDialog,
    QDialogButtonBox,
    QFormLayout,
    QLabel,
    QPushButton,
    QVBoxLayout,
)

from .. import engine, native
from ..plugin import tr


class SettingsDialog(QDialog):
    def __init__(self, parent=None):
        super().__init__(parent)
        self.setWindowTitle(tr("Wayfarer settings"))
        layout = QVBoxLayout(self)
        form = QFormLayout()
        self.library = QgsFileWidget()
        self.library.setStorageMode(QgsFileWidget.GetFile)
        self.library.setFilter(tr("Wayfarer C library (*.so *.dylib *.dll);;All files (*)"))
        self.library.setFilePath(engine.setting("libraryPath", "") or "")
        self.library.lineEdit().setPlaceholderText(tr("Bundled library, or WAYFARER_LIBRARY"))
        form.addRow(tr("Wayfarer library"), self.library)
        self.package = QgsFileWidget()
        self.package.setStorageMode(QgsFileWidget.GetFile)
        self.package.setFilter(tr("Wayfarer routing packages (*.mrt)"))
        self.package.setFilePath(engine.default_package_path())
        form.addRow(tr("Default routing package"), self.package)
        layout.addLayout(form)
        self.status = QLabel()
        self.status.setWordWrap(True)
        layout.addWidget(self.status)
        check = QPushButton(tr("Check"))
        check.clicked.connect(self.check)
        buttons = QDialogButtonBox(QDialogButtonBox.Ok | QDialogButtonBox.Cancel)
        buttons.addButton(check, QDialogButtonBox.ActionRole)
        buttons.accepted.connect(self.accept)
        buttons.rejected.connect(self.reject)
        layout.addWidget(buttons)
        self.resize(560, 220)
        self.check()

    def check(self):
        lines = []
        try:
            lib = native.load(self.library.filePath() or None, reload=True)
            versions = lib.versions
            lines.append(
                tr("Library {} (ABI {}), package formats {}–{}; compiler: {}; search and rescue: {}").format(
                    versions.get("library"),
                    versions.get("abi"),
                    *(versions.get("readableFormats") or ["?", "?"]),
                    tr("yes") if lib.has_compiler else tr("no"),
                    tr("yes") if lib.has_sar else tr("no"),
                )
            )
            lines.append(lib.path)
        except native.LibraryNotFound as error:
            lines.append(str(error))
        path = self.package.filePath()
        if path:
            try:
                package = engine.open_package(path)
                info = package.info
                lines.append(
                    tr("Package {}: {} edges, dataset {}").format(
                        info.get("graphId"), info.get("edgeCount"), (info.get("datasetHash") or "")[:12]
                    )
                )
            except Exception as error:
                lines.append(tr("Package: ") + str(error))
        self.status.setText("\n".join(lines))

    def accept(self):
        engine.set_setting("libraryPath", self.library.filePath() or "")
        engine.set_setting("packagePath", self.package.filePath() or "")
        super().accept()
