package org.phonehop.helper;

import android.content.ContentResolver;
import android.content.ContentUris;
import android.content.ContentValues;
import android.database.Cursor;
import android.net.Uri;
import android.provider.Telephony;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.HashSet;
import java.util.List;
import java.util.Map;
import java.util.Set;
import org.json.JSONArray;
import org.json.JSONObject;

final class Messages {
    private static final Uri SMS = Uri.parse("content://sms");
    private static final Uri MMS = Uri.parse("content://mms");
    private static final int BATCH = 500;
    /** A larger attachment is left out and named: it has to fit into memory. */
    private static final int LARGEST_FILE = 64 << 20;

    private Messages() {}

    static void export(Phone phone, Wire wire, boolean files) throws Exception {
        ContentResolver cr = phone.getContentResolver();
        Calls.sims(cr, wire);
        long count = 0;
        try (Cursor c = Rows.query(cr, SMS, null, null, "date")) {
            for (; c.moveToNext(); count++) {
                wire.line(new JSONObject().put("sms", Rows.json(c)));
            }
        }
        Map<Long, JSONArray> threads = threads(cr);
        try (Cursor c = Rows.query(cr, MMS, null, null, "date")) {
            for (; c.moveToNext(); count++) {
                exportOne(cr, wire, Rows.json(c), threads, files);
            }
        }
        wire.endExport(count);
    }

    /** Who is in each conversation, without the phone's own number. */
    private static Map<Long, JSONArray> threads(ContentResolver cr) {
        Map<String, String> addresses = new HashMap<>();
        try (Cursor c = Rows.query(cr, Uri.parse("content://mms-sms/canonical-addresses"), null,
                null, null)) {
            while (c.moveToNext()) {
                addresses.put(c.getString(c.getColumnIndexOrThrow("_id")),
                        c.getString(c.getColumnIndexOrThrow("address")));
            }
        }
        Map<Long, JSONArray> threads = new HashMap<>();
        try (Cursor c = Rows.query(cr, Uri.parse("content://mms-sms/conversations?simple=true"),
                new String[] {"_id", "recipient_ids"}, null, null)) {
            while (c.moveToNext()) {
                JSONArray people = new JSONArray();
                for (String id : String.valueOf(c.getString(1)).split(" ")) {
                    if (addresses.get(id) != null) {
                        people.put(addresses.get(id));
                    }
                }
                threads.put(c.getLong(0), people);
            }
        }
        return threads;
    }

    private static void exportOne(ContentResolver cr, Wire wire, JSONObject mms,
            Map<Long, JSONArray> threads, boolean files) throws Exception {
        long id = mms.getLong("_id");
        JSONArray addrs = rows(cr, Uri.parse("content://mms/" + id + "/addr"), null);
        JSONArray parts = rows(cr, Uri.parse("content://mms/" + id + "/part"), "seq");
        JSONObject o = new JSONObject().put("mms", mms).put("addrs", addrs).put("parts", parts);
        JSONArray people = threads.get(mms.optLong("thread_id"));
        o.put("thread", people == null ? new JSONArray() : people);
        List<Integer> withFile = new ArrayList<>();
        for (int i = 0; i < parts.length() && files; i++) {
            // Android keeps text in the row; everything else is a file, with its path in _data.
            if (parts.getJSONObject(i).has("_data")) {
                withFile.add(i);
            }
        }
        wire.line(o.put("files", withFile.size()));
        for (int i : withFile) {
            JSONObject part = new JSONObject().put("part", i);
            Uri uri = Uri.parse("content://mms/part/" + parts.getJSONObject(i).getLong("_id"));
            byte[] file = null;
            try (InputStream in = cr.openInputStream(uri)) {
                file = Contacts.all(in);
            } catch (IOException | RuntimeException e) {
                part.put("error", Main.reason(e));
            }
            if (file != null && file.length > LARGEST_FILE) {
                file = null;
                part.put("error", "larger than 64 MB");
            }
            if (file != null) {
                part.put("bytes", file.length);
            }
            wire.line(part);
            if (file != null) {
                wire.bytes(file);
            }
        }
    }

    private static JSONArray rows(ContentResolver cr, Uri uri, String sort) throws Exception {
        JSONArray all = new JSONArray();
        try (Cursor c = Rows.query(cr, uri, null, null, sort)) {
            while (c.moveToNext()) {
                all.put(Rows.json(c));
            }
        }
        return all;
    }

    static void importAll(Phone phone, Wire wire) throws Exception {
        ContentResolver cr = phone.getContentResolver();
        Set<String> smsColumns = Rows.columns(cr, SMS);
        Set<String> mmsColumns = Rows.columns(cr, MMS);
        List<ContentValues> batch = new ArrayList<>();
        for (JSONObject o = wire.read(); o != null; o = wire.read()) {
            if (o.has("sms")) {
                batch.add(Rows.values(o.getJSONObject("sms"), smsColumns));
                if (batch.size() == BATCH) {
                    Calls.insert(cr, SMS, batch, wire);
                }
                continue;
            }
            byte[][] files = new byte[o.getJSONArray("parts").length()][];
            for (int left = o.getInt("files"); left > 0; left--) {
                JSONObject part = wire.read();
                files[part.getInt("part")] = wire.readBytes(part.getInt("bytes"));
            }
            try {
                importOne(phone, o, files, mmsColumns);
                wire.wrote(1);
            } catch (Exception e) {
                wire.failed(e);
            }
        }
        Calls.insert(cr, SMS, batch, wire);
        wire.endImport();
    }

    /** As Android's own PduPersister: parts under a number that no message has, then the rest. */
    private static void importOne(Phone phone, JSONObject o, byte[][] files, Set<String> known)
            throws Exception {
        ContentResolver cr = phone.getContentResolver();
        Uri draft = Uri.parse("content://mms/" + System.currentTimeMillis() + "/part");
        Uri message = null;
        try {
            JSONArray parts = o.getJSONArray("parts");
            for (int i = 0; i < parts.length(); i++) {
                Uri part = cr.insert(draft, Rows.values(parts.getJSONObject(i), null));
                if (part == null) {
                    throw new IllegalStateException("the phone refused an attachment");
                }
                if (files[i] != null) {
                    try (OutputStream out = cr.openOutputStream(part)) {
                        out.write(files[i]);
                    }
                }
            }
            Set<String> people = new HashSet<>();
            for (int i = 0; i < o.getJSONArray("thread").length(); i++) {
                people.add(o.getJSONArray("thread").getString(i));
            }
            ContentValues v = Rows.values(o.getJSONObject("mms"), known);
            v.put("thread_id", Telephony.Threads.getOrCreateThreadId(phone, people));
            message = cr.insert(MMS, v);
            // Without the app op Android writes nothing and answers with the number 0.
            long id = message == null ? 0 : ContentUris.parseId(message);
            if (id <= 0) {
                message = null;
                throw new IllegalStateException("the phone ignored the message");
            }
            ContentValues mid = new ContentValues();
            mid.put("mid", id);
            cr.update(draft, mid, null, null);
            JSONArray addrs = o.getJSONArray("addrs");
            for (int i = 0; i < addrs.length(); i++) {
                cr.insert(Uri.parse("content://mms/" + id + "/addr"),
                        Rows.values(addrs.getJSONObject(i), null));
            }
        } catch (Exception e) {
            // Half a message would look like the whole one to the next run.
            cr.delete(draft, null, null);
            if (message != null) {
                cr.delete(message, null, null);
            }
            throw e;
        }
    }
}
