package org.phonehop.helper;

import java.io.FileDescriptor;
import java.io.FileInputStream;
import java.io.FileOutputStream;

/** phonehop's helper. adb's shell runs it with app_process; it is never installed. */
public final class Main {
    private static final int LONGEST_REASON = 200;

    private Main() {}

    public static void main(String[] args) {
        int code = 1;
        Wire wire = new Wire(
                new FileInputStream(FileDescriptor.in), new FileOutputStream(FileDescriptor.out));
        // What Android itself prints must not get between the lines.
        System.setOut(System.err);
        try {
            run(args, Phone.open(), wire);
            code = 0;
        } catch (Throwable e) {
            System.err.println(reason(e));
        }
        System.exit(code); // Android's own threads would keep the process alive
    }

    private static void run(String[] args, Phone phone, Wire wire) throws Exception {
        boolean files = args.length < 3 || !args[2].equals("no-files");
        switch (args.length < 2 ? "" : args[0] + " " + args[1]) {
            case "export contacts": Contacts.export(phone, wire, files); break;
            case "export calls": Calls.export(phone, wire); break;
            case "export messages": Messages.export(phone, wire, files); break;
            case "export calendar": CalendarsHelper.export(phone, wire); break;
            case "import contacts": Contacts.importAll(phone, wire); break;
            case "import calls": Calls.importAll(phone, wire); break;
            case "import messages": Messages.importAll(phone, wire); break;
            case "import calendar": CalendarsHelper.importAll(phone, wire); break;
            default: throw new IllegalArgumentException("unknown command");
        }
    }

    /** One line for the report. Never with values of a row: those are private. */
    static String reason(Throwable e) {
        Throwable cause = e;
        while (cause.getCause() != null) {
            cause = cause.getCause();
        }
        String text = cause.getClass().getSimpleName();
        // SQLite's messages quote the statement, and with it what somebody wrote.
        if (cause.getMessage() != null && !(cause instanceof android.database.SQLException)) {
            text += ": " + cause.getMessage().replace('\n', ' ');
        }
        return text.length() > LONGEST_REASON ? text.substring(0, LONGEST_REASON) : text;
    }
}
