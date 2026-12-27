package com.forresttechnologies.emupilot;

import android.content.Context;
import android.content.pm.ProviderInfo;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.CancellationSignal;
import android.os.ParcelFileDescriptor;
import android.provider.DocumentsContract;
import android.provider.DocumentsContract.Document;
import android.provider.DocumentsContract.Root;
import android.provider.DocumentsProvider;
import android.system.ErrnoException;
import android.system.Os;
import android.webkit.MimeTypeMap;
import java.io.File;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.util.ArrayDeque;
import java.util.Arrays;
import java.util.Locale;

/**
 * Shows the files of all spaces in the file manager of Android. Other apps can open those that somebody picks there, and
 * nothing else. Every file has the path that programs know it by, with the name of the space in front.
 */
public class Files extends DocumentsProvider {
    private static final String TOP = "/";
    /** Stands for the folder that all spaces have in common. The names of spaces have no big letters. */
    private static final String SHARED = "Shared";

    private File shelf;
    private String authority;

    @Override
    public void attachInfo(Context context, ProviderInfo info) {
        // This is the first of the app that runs. Android closes what an app makes to everybody else, but in a space
        // there are other users, and they should be able to read what was put there for them. Other apps still cannot
        // open the folder that everything is in.
        Os.umask(0022);
        authority = info.authority;
        super.attachInfo(context, info);
    }

    @Override
    public boolean onCreate() {
        shelf = new File(getContext().getFilesDir(), "preview-1/spaces");
        return true;
    }

    private static String link(File file) {
        try {
            return Os.readlink(file.getPath());
        } catch (ErrnoException e) {
            return null;
        }
    }

    /** The folder with the files of a space, or null. */
    private File root(String space) {
        File root = space.equals(SHARED) ? new File(shelf, ".shared") : new File(new File(shelf, space), "root");
        return !space.isEmpty() && space.charAt(0) != '.' && root.isDirectory() ? root : null;
    }

    /**
     * Finds what programs in the space find under a path. Links there mean something else than on the device, so they are
     * followed here, and never lead out of the space. One at the end is only followed with 'last'.
     */
    private File find(String id, boolean last) throws FileNotFoundException {
        String[] parts = id.substring(1).split("/", 2);
        File root = root(parts[0]);
        if (root == null) {
            throw new FileNotFoundException(id);
        }
        ArrayDeque<String> rest = new ArrayDeque<>();
        if (parts.length > 1) {
            rest.addAll(Arrays.asList(parts[1].split("/")));
        }
        ArrayDeque<String> path = new ArrayDeque<>();
        int links = 0;
        while (!rest.isEmpty()) {
            String part = rest.pop();
            if (part.isEmpty() || part.equals(".")) {
                continue;
            }
            if (part.equals("..")) {
                path.pollLast();
                continue;
            }
            path.addLast(part);
            if (path.size() == 1 && part.equals("shared") && !parts[0].equals(SHARED)) {
                root = root(SHARED);
                if (root == null) {
                    throw new FileNotFoundException(id);
                }
                path.clear();
                continue;
            }
            String target = rest.isEmpty() && !last ? null : link(new File(root, String.join("/", path)));
            if (target != null) {
                if (++links > 40) {
                    throw new FileNotFoundException(id);
                }
                path.removeLast();
                if (target.startsWith("/")) {
                    path.clear();
                }
                String[] more = target.split("/");
                for (int at = more.length - 1; at >= 0; at--) {
                    rest.push(more[at]);
                }
            }
        }
        return new File(root, String.join("/", path));
    }

    /** Whether it is a space or the folder that they have in common, which this neither renames nor deletes. */
    private static boolean isFixed(String id) {
        int end = id.indexOf('/', 1);
        return end < 0 || id.substring(end).equals("/shared");
    }

    private static String parent(String id) {
        int end = id.lastIndexOf('/');
        return end == 0 ? TOP : id.substring(0, end);
    }

    private static String child(String id, String name) {
        return id.equals(TOP) ? id + name : id + "/" + name;
    }

    private void changed(String folder) {
        Uri uri = DocumentsContract.buildChildDocumentsUri(authority, folder);
        getContext().getContentResolver().notifyChange(uri, null);
    }

    private static String kind(String name) {
        String end = name.lastIndexOf('.') < 0 ? "" : name.substring(name.lastIndexOf('.') + 1);
        String kind = MimeTypeMap.getSingleton().getMimeTypeFromExtension(end.toLowerCase(Locale.ROOT));
        return kind == null ? "application/octet-stream" : kind;
    }

    @Override
    public Cursor queryRoots(String[] columns) {
        MatrixCursor all = new MatrixCursor(columns != null ? columns : new String[] {
            Root.COLUMN_ROOT_ID, Root.COLUMN_DOCUMENT_ID, Root.COLUMN_TITLE, Root.COLUMN_SUMMARY, Root.COLUMN_ICON,
            Root.COLUMN_FLAGS, Root.COLUMN_AVAILABLE_BYTES
        });
        Context context = getContext();
        all.newRow()
                .add(Root.COLUMN_ROOT_ID, "spaces")
                .add(Root.COLUMN_DOCUMENT_ID, TOP)
                .add(Root.COLUMN_TITLE, context.getApplicationInfo().loadLabel(context.getPackageManager()))
                .add(Root.COLUMN_SUMMARY, "Files of all spaces")
                .add(Root.COLUMN_ICON, context.getApplicationInfo().icon)
                .add(Root.COLUMN_FLAGS, Root.FLAG_LOCAL_ONLY | Root.FLAG_SUPPORTS_CREATE | Root.FLAG_SUPPORTS_IS_CHILD)
                .add(Root.COLUMN_AVAILABLE_BYTES, context.getFilesDir().getUsableSpace());
        return all;
    }

    private static MatrixCursor documents(String[] columns) {
        return new MatrixCursor(columns != null ? columns : new String[] {
            Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME, Document.COLUMN_MIME_TYPE, Document.COLUMN_FLAGS,
            Document.COLUMN_SIZE, Document.COLUMN_LAST_MODIFIED
        });
    }

    private void add(MatrixCursor all, String id) {
        String name = id.substring(id.lastIndexOf('/') + 1);
        File file = shelf;
        try {
            file = id.equals(TOP) ? shelf : find(id, true);
        } catch (FileNotFoundException e) {
            // A link that leads nowhere is there all the same.
        }
        boolean folder = file.isDirectory();
        int flags = isFixed(id) ? 0 : Document.FLAG_SUPPORTS_DELETE | Document.FLAG_SUPPORTS_RENAME;
        if (file.canWrite() && !id.equals(TOP)) {
            flags |= folder ? Document.FLAG_DIR_SUPPORTS_CREATE : Document.FLAG_SUPPORTS_WRITE;
        }
        all.newRow()
                .add(Document.COLUMN_DOCUMENT_ID, id)
                .add(Document.COLUMN_DISPLAY_NAME, name.equals(SHARED) ? "shared" : name)
                .add(Document.COLUMN_MIME_TYPE, folder ? Document.MIME_TYPE_DIR : kind(name))
                .add(Document.COLUMN_FLAGS, flags)
                .add(Document.COLUMN_SIZE, folder ? null : file.length())
                .add(Document.COLUMN_LAST_MODIFIED, file.lastModified());
    }

    @Override
    public Cursor queryDocument(String id, String[] columns) throws FileNotFoundException {
        if (!id.equals(TOP) && !find(id, true).exists() && link(find(id, false)) == null) {
            throw new FileNotFoundException(id);
        }
        MatrixCursor all = documents(columns);
        add(all, id);
        return all;
    }

    @Override
    public Cursor queryChildDocuments(String id, String[] columns, String order) throws FileNotFoundException {
        MatrixCursor all = documents(columns);
        boolean top = id.equals(TOP);
        if (top && root(SHARED) != null) {
            add(all, child(TOP, SHARED));
        }
        String[] names = (top ? shelf : find(id, true)).list();
        for (String name : names == null ? new String[0] : names) {
            if (!top || root(name) != null) {
                add(all, child(id, name));
            }
        }
        all.setNotificationUri(getContext().getContentResolver(), DocumentsContract.buildChildDocumentsUri(authority, id));
        return all;
    }

    @Override
    public boolean isChildDocument(String folder, String id) {
        // Whoever was given a folder does not get out of it by going up.
        if ((id + "/").contains("/../") || !(folder.equals(TOP) || id.startsWith(folder + "/"))) {
            return false;
        }
        if (folder.lastIndexOf('/') == 0) {
            return true;
        }
        // Nor through a link that leads out of it. Those in a whole space never leave the space.
        try {
            return find(id, true).toPath().startsWith(find(folder, true).toPath());
        } catch (FileNotFoundException e) {
            return false;
        }
    }

    @Override
    public ParcelFileDescriptor openDocument(String id, String mode, CancellationSignal signal)
            throws FileNotFoundException {
        File file = find(id, true);
        // Others wait for somebody at their other end, maybe for ever.
        if (!file.isFile()) {
            throw new FileNotFoundException(id + " is no file.");
        }
        return ParcelFileDescriptor.open(file, ParcelFileDescriptor.parseMode(mode));
    }

    private static String checked(String name) throws FileNotFoundException {
        if (name.isEmpty() || name.equals(".") || name.equals("..") || name.indexOf('/') >= 0) {
            throw new FileNotFoundException("No file can be called '" + name + "'.");
        }
        return name;
    }

    @Override
    public String createDocument(String folder, String kind, String name) throws FileNotFoundException {
        if (folder.equals(TOP)) {
            throw new FileNotFoundException("New spaces are made in the app.");
        }
        checked(name);
        File in = find(folder, true);
        int dot = name.lastIndexOf('.');
        String free = name;
        for (int count = 1; new File(in, free).exists(); count++) {
            free = dot > 0 ? name.substring(0, dot) + " (" + count + ")" + name.substring(dot) : name + " (" + count + ")";
        }
        File file = new File(in, free);
        try {
            if (!(kind.equals(Document.MIME_TYPE_DIR) ? file.mkdir() : file.createNewFile())) {
                throw new IOException("It cannot be made.");
            }
        } catch (IOException e) {
            throw new FileNotFoundException(free + ": " + e.getMessage());
        }
        changed(folder);
        return child(folder, free);
    }

    /** Deletes something with all that is in it. Links are deleted, and what they lead to is not. */
    private static boolean delete(File file) {
        if (file.isDirectory() && link(file) == null) {
            File[] inside = file.listFiles();
            for (File one : inside == null ? new File[0] : inside) {
                delete(one);
            }
        }
        return file.delete();
    }

    @Override
    public void deleteDocument(String id) throws FileNotFoundException {
        if (isFixed(id) || !delete(find(id, false))) {
            throw new FileNotFoundException(id + " cannot be deleted.");
        }
        revokeDocumentPermission(id);
        changed(parent(id));
    }

    @Override
    public String renameDocument(String id, String name) throws FileNotFoundException {
        String renamed = child(parent(id), checked(name));
        File to = isFixed(id) || isFixed(renamed) ? shelf : find(renamed, false);
        if (to.exists() || link(to) != null || !find(id, false).renameTo(to)) {
            throw new FileNotFoundException(id + " cannot be renamed to " + name + ".");
        }
        revokeDocumentPermission(id);
        changed(parent(id));
        return renamed;
    }
}
