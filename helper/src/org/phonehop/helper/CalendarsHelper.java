package org.phonehop.helper;

import android.content.ContentResolver;
import android.content.ContentUris;
import android.content.ContentValues;
import android.database.Cursor;
import android.net.Uri;
import android.provider.CalendarContract;
import android.provider.CalendarContract.Attendees;
import android.provider.CalendarContract.Calendars;
import android.provider.CalendarContract.Events;
import android.provider.CalendarContract.Reminders;
import java.io.StringWriter;
import java.io.Writer;
import java.text.ParseException;
import java.text.SimpleDateFormat;
import java.util.Date;
import java.util.HashMap;
import java.util.HashSet;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.TimeZone;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

final class CalendarsHelper {
    private static final String OWNER = "phonehop";
    private static final String[] EVENT = {
        "_id", "original_id", "uid2445", "title", "description", "eventLocation", "dtstart",
        "dtend", "duration", "eventTimezone", "eventEndTimezone", "allDay", "rrule", "rdate",
        "exrule", "exdate", "originalInstanceTime", "originalAllDay", "eventStatus",
        "availability", "accessLevel", "organizer"
    };

    private CalendarsHelper() {}

    static void export(Phone phone, Wire wire) throws Exception {
        ContentResolver cr = phone.getContentResolver();
        long count = 0;
        try (Cursor c = Rows.query(cr, Calendars.CONTENT_URI, new String[] {"_id", "account_type",
                "calendar_displayName", "calendar_color", "calendar_timezone"}, null, "_id")) {
            while (c.moveToNext()) {
                wire.line(new JSONObject().put("calendar", Rows.json(c)));
                Set<String> zones = new HashSet<>();
                try (Cursor e = Rows.query(cr, Events.CONTENT_URI, EVENT,
                        "deleted=0 AND calendar_id=" + c.getLong(0), "dtstart")) {
                    for (; e.moveToNext(); count++) {
                        JSONObject row = Rows.json(e);
                        String tz = row.optString("eventTimezone");
                        if (row.optInt("allDay") == 0 && !utc(tz) && zones.add(tz)) {
                            zone(wire, tz, row.optLong("dtstart"));
                        }
                        wire.line(new JSONObject().put("event", event(cr, row)));
                    }
                }
            }
        }
        wire.endExport(count);
    }

    private static boolean utc(String tz) {
        return tz == null || tz.isEmpty() || tz.equals("UTC");
    }

    /** The rules of a time zone from `start` on, from Android's own data (a hidden class). */
    private static void zone(Wire wire, String tz, long start) throws Exception {
        try {
            Class<?> type = Class.forName("android.icu.util.VTimeZone");
            Object rules = type.getMethod("create", String.class).invoke(null, tz);
            StringWriter text = new StringWriter();
            type.getMethod("write", Writer.class, long.class).invoke(rules, text, start);
            wire.line(new JSONObject().put("zone", tz).put("text", text.toString()));
        } catch (ReflectiveOperationException e) {
            System.err.println("time zone: " + Main.reason(e)); // the event still names it
        }
    }

    private static JSONObject event(ContentResolver cr, JSONObject row) throws Exception {
        long id = row.getLong("_id");
        boolean allDay = row.optInt("allDay") == 1;
        String tz = row.optString("eventTimezone");
        boolean repeats = row.has("rrule") || row.has("rdate");
        JSONObject start = moment(row.optLong("dtstart"), tz, allDay, repeats);
        row.put("start", start);
        if (row.has("dtend")) {
            String endTz = row.optString("eventEndTimezone", tz);
            row.put("end", moment(row.getLong("dtend"), endTz, allDay, repeats));
        }
        if (row.has("originalInstanceTime")) {
            // In the time zone that a restore gives the event, which is that of its start: only
            // then does the new phone's own export say the same, and the date counts as there.
            row.put("instance", moment(row.getLong("originalInstanceTime"),
                    start.optString("tz", "UTC"), row.optInt("originalAllDay") == 1, false));
        }
        JSONArray minutes = new JSONArray();
        try (Cursor c = Rows.query(cr, Reminders.CONTENT_URI, new String[] {"minutes"},
                "event_id=" + id, "minutes")) {
            while (c.moveToNext()) {
                minutes.put(c.getInt(0));
            }
        }
        JSONArray guests = new JSONArray();
        try (Cursor c = Rows.query(cr, Attendees.CONTENT_URI,
                new String[] {"attendeeName", "attendeeEmail"}, "event_id=" + id, null)) {
            while (c.moveToNext()) {
                guests.put(new JSONObject().put("name", c.isNull(0) ? "" : c.getString(0))
                        .put("email", c.isNull(1) ? "" : c.getString(1)));
            }
        }
        return row.put("reminders", minutes).put("guests", guests);
    }

    private static SimpleDateFormat format(String tz, boolean allDay) {
        SimpleDateFormat f =
                new SimpleDateFormat(allDay ? "yyyyMMdd" : "yyyyMMdd'T'HHmmss", Locale.US);
        f.setTimeZone(TimeZone.getTimeZone(allDay || utc(tz) ? "UTC" : tz));
        return f;
    }

    static JSONObject moment(long ms, String tz, boolean allDay) throws JSONException {
        String text = format(tz, allDay).format(new Date(ms));
        if (allDay) {
            return new JSONObject().put("text", text);
        }
        return utc(tz) ? new JSONObject().put("text", text + "Z")
                : new JSONObject().put("text", text).put("tz", tz);
    }

    /**
     * One hour comes twice when summer time ends, and only UTC says which of the two is meant. A
     * repeated event keeps its time zone: its other dates go by that.
     */
    private static JSONObject moment(long ms, String tz, boolean allDay, boolean repeats)
            throws JSONException, ParseException {
        JSONObject local = moment(ms, tz, allDay);
        boolean clear = allDay || repeats || Math.abs(millis(local) - ms) < 1000;
        return clear ? local : moment(ms, "UTC", false);
    }

    static boolean allDay(JSONObject moment) throws JSONException {
        return !moment.getString("text").contains("T");
    }

    static long millis(JSONObject moment) throws JSONException, ParseException {
        String tz = moment.optString("tz");
        return format(tz, allDay(moment)).parse(moment.getString("text").replace("Z", "")).getTime();
    }

    static void importAll(Phone phone, Wire wire) throws Exception {
        ContentResolver cr = phone.getContentResolver();
        long calendar = 0;
        Uri events = null;
        Map<String, Long> ids = new HashMap<>();
        for (JSONObject o = wire.read(); o != null; o = wire.read()) {
            if (o.has("calendar")) {
                calendar = calendar(cr, o.getJSONObject("calendar"));
                events = events(cr, calendar);
                ids = ids(cr, calendar);
                continue;
            }
            try {
                write(cr, calendar, events, o.getJSONObject("event"), ids);
                wire.wrote(1);
            } catch (Exception e) {
                wire.failed(e);
            }
        }
        wire.endImport();
    }

    /** The phone's own calendar with this name; made when it is not there. */
    private static long calendar(ContentResolver cr, JSONObject o) throws Exception {
        String name = o.getString("calendar_displayName");
        try (Cursor c = cr.query(Calendars.CONTENT_URI, new String[] {"_id"},
                "account_type=? AND calendar_displayName=?",
                new String[] {CalendarContract.ACCOUNT_TYPE_LOCAL, name}, "_id")) {
            if (c != null && c.moveToFirst()) {
                return c.getLong(0);
            }
        }
        ContentValues v = Rows.values(o, null);
        v.put(Calendars.ACCOUNT_NAME, OWNER);
        v.put(Calendars.ACCOUNT_TYPE, CalendarContract.ACCOUNT_TYPE_LOCAL);
        v.put(Calendars.OWNER_ACCOUNT, OWNER);
        v.put(Calendars.NAME, name);
        v.put(Calendars.CALENDAR_ACCESS_LEVEL, Calendars.CAL_ACCESS_OWNER);
        v.put(Calendars.VISIBLE, 1);
        v.put(Calendars.SYNC_EVENTS, 1);
        // Android lets only a sync adapter make a calendar.
        Uri uri = asSyncAdapter(Calendars.CONTENT_URI, OWNER, CalendarContract.ACCOUNT_TYPE_LOCAL);
        return ContentUris.parseId(cr.insert(uri, v));
    }

    /**
     * Events are written as the calendar's sync adapter. Android pairs a repeated event with its
     * exceptions only by `_sync_id` and `original_sync_id`, which only a sync adapter may write.
     * Only into a calendar of the phone alone: in an account's calendar, a row written this way
     * is never uploaded.
     */
    private static Uri events(ContentResolver cr, long calendar) {
        try (Cursor c = Rows.query(cr, Calendars.CONTENT_URI,
                new String[] {Calendars.ACCOUNT_NAME, Calendars.ACCOUNT_TYPE}, "_id=" + calendar,
                null)) {
            if (!c.moveToFirst()) {
                throw new IllegalStateException("the calendar is gone");
            }
            if (!CalendarContract.ACCOUNT_TYPE_LOCAL.equals(c.getString(1))) {
                throw new IllegalStateException("not a calendar of the phone alone");
            }
            return asSyncAdapter(Events.CONTENT_URI, c.getString(0), c.getString(1));
        }
    }

    private static Uri asSyncAdapter(Uri uri, String account, String type) {
        return uri.buildUpon()
                .appendQueryParameter(CalendarContract.CALLER_IS_SYNCADAPTER, "true")
                .appendQueryParameter(Calendars.ACCOUNT_NAME, account)
                .appendQueryParameter(Calendars.ACCOUNT_TYPE, type)
                .build();
    }

    /** The repeated events that are there already: an exception needs the row of its event. */
    private static Map<String, Long> ids(ContentResolver cr, long calendar) {
        Map<String, Long> ids = new HashMap<>();
        try (Cursor c = Rows.query(cr, Events.CONTENT_URI, new String[] {"_id", "uid2445"},
                "deleted=0 AND original_id IS NULL AND uid2445 IS NOT NULL AND calendar_id="
                        + calendar, null)) {
            while (c.moveToNext()) {
                ids.put(c.getString(1), c.getLong(0));
            }
        }
        return ids;
    }

    private static void write(ContentResolver cr, long calendar, Uri events, JSONObject o,
            Map<String, Long> ids) throws Exception {
        JSONObject start = o.getJSONObject("start");
        ContentValues v = Rows.values(o.getJSONObject("columns"), null);
        v.put("calendar_id", calendar);
        v.put("dtstart", millis(start));
        v.put("allDay", allDay(start) ? 1 : 0);
        v.put("eventTimezone", allDay(start) ? "UTC" : start.optString("tz", "UTC"));
        if (o.has("end")) {
            v.put("dtend", millis(o.getJSONObject("end")));
        } else if (o.has("seconds")) {
            // A single event that only had a duration: Android drops that, and with it the end.
            v.put("dtend", v.getAsLong("dtstart") + 1000 * o.getLong("seconds"));
        }
        String uid = o.getString("uid");
        if (o.has("instance")) {
            Long parent = ids.get(uid);
            if (parent == null) {
                throw new IllegalStateException("the repeated event of an exception is missing");
            }
            JSONObject instance = o.getJSONObject("instance");
            v.put("original_id", parent);
            v.put("original_sync_id", uid);
            v.put("originalInstanceTime", millis(instance));
            v.put("originalAllDay", allDay(instance) ? 1 : 0);
        }
        if (!o.has("instance")) {
            v.put("_sync_id", uid);
        }
        v.put("uid2445", uid);
        JSONArray minutes = o.getJSONArray("reminders");
        v.put("hasAlarm", minutes.length() > 0 ? 1 : 0);
        long id = ContentUris.parseId(cr.insert(events, v));
        if (!o.has("instance")) {
            ids.put(uid, id);
        }
        for (int i = 0; i < minutes.length(); i++) {
            ContentValues r = new ContentValues();
            r.put("event_id", id);
            r.put("minutes", minutes.getInt(i));
            r.put("method", Reminders.METHOD_ALERT);
            cr.insert(Reminders.CONTENT_URI, r);
        }
    }
}
