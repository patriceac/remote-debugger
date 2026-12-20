package com.patrice.remotedebugger;

import com.patrice.remotedebugger.MobileFiles.Entry;

import org.json.JSONArray;
import org.json.JSONObject;
import org.junit.Test;

import java.util.List;

import static org.junit.Assert.*;

public class FolderTransferTest {
    private static final Entry ROOT = new Entry("Photos", "C:\\Photos", true, 0);

    @Test public void multipleSelectionsKeepNestedFilesAndEmptyFolders() throws Exception {
        var note = new Entry("Note.txt", "C:\\Note.txt", false, 5);
        var empty = new Entry("Photos\\Empty", "C:\\Photos\\Empty", true, 0);
        var image = new Entry("Photos\\1.jpg", "C:\\Photos\\1.jpg", false, 400);
        var files = new JSONArray().put(item(ROOT)).put(item(empty)).put(item(image)).put(item(note));
        assertEquals(List.of(ROOT, empty, image, note), FolderTransfer.manifest(List.of(ROOT, note), files));
    }

    @Test public void manifestRejectsUnexpectedPathsAndIncompleteTrees() {
        for (String invalid : List.of("Photos\\..\\x", "Photos\\missing\\x", "Elsewhere")) {
            var file = new Entry(invalid, "C:\\" + invalid, false, 0);
            assertThrows(UiError.Io.class, () -> FolderTransfer.manifest(List.of(ROOT), new JSONArray().put(item(ROOT)).put(item(file))));
        }
        var forged = item(new Entry("Photos\\x", "C:\\Elsewhere\\x", false, 2));
        assertThrows(UiError.Io.class, () -> FolderTransfer.manifest(List.of(ROOT), new JSONArray().put(item(ROOT)).put(forged)));
        assertThrows(UiError.Io.class, () -> FolderTransfer.manifest(List.of(ROOT), new JSONArray()));
    }

    @Test public void uploadRejectsReservedNamesAndNonLeafNames() {
        for (String name : List.of("NUL.txt", "COM1", "..", "folder\\name", "a\nb", "foo:bar", "x/y"))
            assertThrows(UiError.Input.class, () -> MobileFiles.target("Photos", name));
    }

    private static JSONObject item(Entry file) {
        return Wire.json("relativePath", file.name(), "sourcePath", file.path(), "directory", file.directory(), "size", file.size());
    }
}
