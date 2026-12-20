package com.patrice.remotedebugger;

import android.content.ContentResolver;
import android.net.Uri;

import java.io.File;
import java.io.FileInputStream;
import java.io.InputStream;
import java.io.IOException;
import java.io.RandomAccessFile;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.security.DigestInputStream;
import java.security.MessageDigest;

final class MobileFiles {
    static final long MAX_BYTES = 16L * 1024 * 1024 * 1024;
    private static final int CHUNK = 256 * 1024, WINDOW = 8 * CHUNK;

    interface Progress { void report(long written, long size); }
    record Entry(String name, String path, boolean directory, long size) {}
    record Download(File data, File checksum) {
        void save(ContentResolver resolver, Uri target, SupportClient.Task job) throws IOException {
            try (var input = new FileInputStream(data); var output = resolver.openOutputStream(target)) {
                if (output == null) throw new UiError.Io(R.string.cannot_open_location);
                byte[] buffer = new byte[CHUNK];
                for (int count; (count = input.read(buffer)) != -1;) {
                    if (job != null) job.check();
                    output.write(buffer, 0, count);
                }
            }
        }

        void remove() throws IOException {
            Files.deleteIfExists(data.toPath());
            Files.deleteIfExists(checksum.toPath());
        }
    }

    static void upload(File cache, SupportClient.Session session, InputStream source, String path,
                       boolean overwrite, SupportClient.Task job, Progress progress) throws Exception {
        var temporary = Files.createTempFile(cache.toPath(), "rd-upload-", ".tmp");
        try {
            var digest = MessageDigest.getInstance("SHA-256");
            long length = 0;
            byte[] buffer = new byte[CHUNK];
            try (var output = Files.newOutputStream(temporary)) {
                for (int count; (count = source.read(buffer)) != -1;) {
                    job.check();
                    length += count;
                    if (length > MAX_BYTES) throw new UiError.Io(R.string.file_too_large);
                    output.write(buffer, 0, count);
                    digest.update(buffer, 0, count);
                }
            }
            String sha = Wire.hex(digest.digest());
            String transfer = Wire.hash(session.peer().fingerprint() + "\n" + path + "\n" + sha + "\n" + overwrite).substring(0, 32);
            job.check();
            session.call("upload.begin", Wire.json("transfer", transfer, "path", path, "size", length, "sha256", sha, "overwrite", overwrite));
            var channel = session.open();
            try (channel; var input = new RandomAccessFile(temporary.toFile(), "r")) {
                job.attach(channel);
                channel.timeout(45000);
                var start = session.request(channel, "file.upload", Wire.json("transfer", transfer), 120);
                var offer = Wire.object(start.data());
                long offset = offer.optLong("offset", -1);
                if (offset < 0 || offset > length || offer.optLong("size", -1) != length) throw new UiError.Io(R.string.invalid_upload_offset);
                input.seek(offset);
                progress.report(offset, length);
                while (offset < length) {
                    long windowEnd = Math.min(length, offset + WINDOW);
                    while (offset < windowEnd) {
                        job.check();
                        int count = (int) Math.min(CHUNK, windowEnd - offset);
                        input.readFully(buffer, 0, count);
                        channel.output.write(buffer, 0, count);
                        offset += count;
                    }
                    channel.output.flush();
                    Object ack = Wire.read(channel.input);
                    if (!(ack instanceof Number n) || n.longValue() != offset) throw new UiError.Io(R.string.invalid_upload_ack);
                    progress.report(offset, length);
                }
                var result = Wire.object(SupportClient.readReply(channel, start.id()).data());
                if (!sha.equalsIgnoreCase(result.optString("sha256"))) throw new UiError.Io(R.string.upload_checksum_unconfirmed);
            } finally { job.detach(channel); }
        } finally { Files.deleteIfExists(temporary); }
    }

    static Download download(File cache, SupportClient.Session session, String path, SupportClient.Task job, Progress progress) throws Exception {
        String id = Wire.hash(session.peer().fingerprint() + "\n" + path);
        File part = new File(cache, "rd-download-" + id + ".part"), checksum = new File(cache, "rd-download-" + id + ".sha256");
        String current = checksum.isFile() && checksum.length() == 64 ? new String(Files.readAllBytes(checksum.toPath()), StandardCharsets.UTF_8) : "";
        long offset = Wire.hashValue(current) && part.isFile() ? part.length() : 0;
        var result = new Download(part, checksum);
        var channel = session.open();
        try (channel; var output = new RandomAccessFile(part, "rw")) {
            job.attach(channel);
            channel.timeout(45000);
            var start = session.request(channel, "file.download", Wire.json("path", path, "offset", offset, "sha256", current), 120);
            var offer = Wire.object(start.data());
            long size = offer.optLong("size", -1), received = offer.optLong("offset", -1);
            String sha = offer.optString("sha256");
            if (!Wire.hashValue(sha) || size < 0 || size > MAX_BYTES || received < 0 || received > size ||
                    (received != 0 && (received != offset || !sha.equals(current))))
                throw new UiError.Io(R.string.invalid_download_metadata);
            output.setLength(received);
            output.seek(received);
            Files.write(checksum.toPath(), Wire.utf8(sha));
            progress.report(received, size);
            byte[] buffer = new byte[CHUNK];
            while (received < size) {
                long windowEnd = Math.min(size, received + WINDOW);
                while (received < windowEnd) {
                    job.check();
                    int count = (int) Math.min(CHUNK, windowEnd - received);
                    channel.input.readFully(buffer, 0, count);
                    output.write(buffer, 0, count);
                    received += count;
                }
                Wire.write(channel.output, received);
                progress.report(received, size);
            }
            var ended = Wire.object(SupportClient.readReply(channel, start.id()).data());
            if (!ended.optBoolean("verified") || !sha.equals(ended.optString("sha256")) || !sha.equals(hashFile(part, job))) {
                result.remove();
                throw new UiError.Io(R.string.download_checksum_mismatch);
            }
            return result;
        } finally { job.detach(channel); }
    }

    private static String hashFile(File file, SupportClient.Task job) throws Exception {
        var digest = MessageDigest.getInstance("SHA-256");
        try (var input = new DigestInputStream(new FileInputStream(file), digest)) {
            byte[] buffer = new byte[CHUNK];
            while (input.read(buffer) != -1) job.check();
        }
        return Wire.hex(digest.digest());
    }

    static String target(String directory, String name) {
        if (name == null || name.isBlank() || name.matches("(?s).*[\\\\/:*?\"<>|\\p{Cntrl}].*") || name.endsWith(".") || name.endsWith(" ") ||
                name.matches("(?i)(CON|PRN|AUX|NUL|COM\\d|LPT\\d)(\\..*)?"))
            throw new UiError.Input(R.string.invalid_windows_filename);
        if (directory.isBlank()) return name;
        return directory.endsWith("\\") ? directory + name : directory + "\\" + name;
    }

    static String parent(String path) {
        int separator = path.lastIndexOf('\\');
        if (separator <= 0 || path.endsWith(":\\")) return "";
        return separator == 2 && path.charAt(1) == ':' ? path.substring(0, 3) : path.substring(0, separator);
    }
}
