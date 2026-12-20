package com.patrice.remotedebugger;

import android.content.Context;
import android.net.Uri;
import android.provider.DocumentsContract.Document;

import com.patrice.remotedebugger.MobileFiles.Entry;

import org.json.JSONArray;
import org.json.JSONObject;

import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.TreeSet;

import static android.provider.DocumentsContract.*;

/** One user-selected document tree, with the same verified file stream as single transfers. */
record FolderTransfer(Context app, SupportClient.Session session, SupportClient.Task job, MobileFiles.Progress progress) {
    private static final int MAX_ENTRIES = 10_000;

    private Object call(String operation, JSONObject arguments) throws Exception {
        job.check();
        try { return session.call(operation, arguments); }
        catch (SupportClient.Rejected error) {
            if ("mobile_unavailable".equals(error.code)) throw new UiError.Io(R.string.folder_host_update);
            throw error;
        }
    }

    void download(List<Entry> selected, Uri tree) throws Exception {
        var files = new ArrayList<Entry>();
        for (int i = 0; i < selected.size(); i += 256) {
            var roots = selected.subList(i, Math.min(i + 256, selected.size()));
            if (roots.stream().noneMatch(Entry::directory)) {
                for (Entry file : roots) MobileFiles.target("", file.name());
                files.addAll(roots);
            } else {
                var paths = new JSONArray();
                for (Entry root : roots) paths.put(root.path());
                files.addAll(manifest(roots, call("files.manifest", Wire.json("paths", paths))));
            }
            if (files.size() > MAX_ENTRIES) throw new UiError.Io(R.string.folder_limit);
        }
        var resolver = app.getContentResolver();
        var folders = new HashMap<String, Uri>();
        folders.put("", buildDocumentUriUsingTree(tree, getTreeDocumentId(tree)));
        long total = files.stream().mapToLong(Entry::size).sum(), written = 0;
        for (Entry file : files) {
            job.check();
            int split = file.name().lastIndexOf('\\');
            String name = file.name().substring(split + 1);
            Uri parent = folders.get(split < 0 ? "" : file.name().substring(0, split));
            if (file.directory()) {
                var directory = createDocument(resolver, parent, Document.MIME_TYPE_DIR, name);
                if (directory == null) throw new UiError.Io(R.string.cannot_open_location);
                folders.put(file.name(), directory);
                continue;
            }
            long offset = written;
            var result = MobileFiles.download(app.getCacheDir(), session, file.path(), job,
                    (bytes, size) -> progress.report(offset + bytes, total - file.size() + size));
            job.check();
            Uri target = createDocument(resolver, parent, "application/octet-stream", name);
            if (target == null) throw new UiError.Io(R.string.cannot_open_location);
            try { result.save(resolver, target, job); }
            catch (Exception failure) {
                try { deleteDocument(resolver, target); }
                catch (Exception cleanup) { failure.addSuppressed(cleanup); }
                throw failure;
            }
            result.remove();
            written += file.size();
        }
    }

    // Validate the entire remote manifest before creating anything in the chosen tree.
    static List<Entry> manifest(List<Entry> selected, Object response) throws Exception {
        if (!(response instanceof JSONArray array) || array.length() > MAX_ENTRIES)
            throw new UiError.Io(R.string.invalid_file_listing);
        var roots = new HashMap<String, Entry>();
        for (var entry : selected) roots.put(entry.name(), entry);
        var names = new TreeSet<>(String.CASE_INSENSITIVE_ORDER);
        var folders = new HashSet<String>();
        var files = new ArrayList<Entry>();
        for (int i = 0; i < array.length(); i++) {
            var item = array.getJSONObject(i);
            String relative = item.getString("relativePath"), path = item.getString("sourcePath");
            int first = relative.indexOf('\\'), last = relative.lastIndexOf('\\');
            var root = roots.get(first < 0 ? relative : relative.substring(0, first));
            boolean folder = item.getBoolean("directory");
            long size = item.getLong("size");
            MobileFiles.target("", relative.substring(last + 1));
            if (root == null || relative.length() > 259 || !names.add(relative) || size < 0 ||
                    (first < 0 ? folder != root.directory() : !folders.contains(relative.substring(0, last))) ||
                    !path.equalsIgnoreCase(root.path() + relative.substring(root.name().length())))
                throw new UiError.Io(R.string.invalid_file_listing);
            if (size > MobileFiles.MAX_BYTES) throw new UiError.Io(R.string.file_too_large);
            if (folder) folders.add(relative);
            files.add(new Entry(relative, path, folder, size));
        }
        if (!names.containsAll(roots.keySet())) throw new UiError.Io(R.string.invalid_file_listing);
        return files;
    }

    void upload(Uri tree, String directory) throws Exception {
        var files = new ArrayList<Entry>();
        var names = new TreeSet<>(String.CASE_INSENSITIVE_ORDER);
        var visited = new HashSet<String>();
        var directories = new JSONArray();
        var resolver = app.getContentResolver();
        String[] columns = {Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE, Document.COLUMN_SIZE};
        for (int i = -1; i < files.size(); i++) {
            job.check();
            Entry parent = i < 0 ? null : files.get(i);
            if (parent != null && !parent.directory()) continue;
            Uri listing = parent == null ? buildDocumentUriUsingTree(tree, getTreeDocumentId(tree))
                    : buildChildDocumentsUriUsingTree(tree, parent.path());
            try (var rows = resolver.query(listing, columns, null, null, null)) {
                if (rows == null || rows.getExtras().getBoolean(EXTRA_LOADING) || rows.getExtras().getString(EXTRA_ERROR) != null)
                    throw new UiError.Io(R.string.cannot_open_location);
                while (rows.moveToNext()) {
                    job.check();
                    String id = rows.getString(0), relative = MobileFiles.target(parent == null ? "" : parent.name(), rows.getString(1));
                    boolean folder = Document.MIME_TYPE_DIR.equals(rows.getString(2));
                    long size = folder ? 0 : Math.max(0, rows.getLong(3));
                    if (files.size() >= MAX_ENTRIES) throw new UiError.Io(R.string.folder_limit);
                    if (size > MobileFiles.MAX_BYTES) throw new UiError.Io(R.string.file_too_large);
                    if (relative.length() > 259 || !names.add(relative) || !visited.add(id))
                        throw new UiError.Io(R.string.invalid_windows_filename);
                    files.add(new Entry(relative, id, folder, size));
                    if (folder) directories.put(Wire.json("relativePath", relative, "directory", true));
                }
            }
            if (parent == null && (files.size() != 1 || !files.get(0).directory())) throw new UiError.Io(R.string.cannot_open_location);
        }
        if (!directory.startsWith("\\\\") && !directory.matches("[A-Za-z]:\\\\.*")) {
            String workspace = Wire.object(session.call("status", Wire.json())).getString("workspace");
            directory = directory.isBlank() ? workspace : workspace + "\\" + directory;
        }
        if (!Wire.object(call("files.createDirectories", Wire.json("directory", directory, "entries", directories))).optBoolean("created"))
            throw new UiError.Io(R.string.upload_failed);
        String prefix = directory.endsWith("\\") ? directory : directory + "\\";
        long total = files.stream().mapToLong(Entry::size).sum(), written = 0;
        for (var file : files) {
            if (file.directory()) continue;
            job.check();
            long offset = written;
            try (var stream = resolver.openInputStream(buildDocumentUriUsingTree(tree, file.path()))) {
                if (stream == null) throw new UiError.Io(R.string.cannot_open_file);
                MobileFiles.upload(app.getCacheDir(), session, stream, prefix + file.name(), false, job,
                        (bytes, size) -> progress.report(offset + bytes, total - file.size() + size));
            }
            written += file.size();
        }
    }
}
