/* QTSOS test utility. Synthetic fixture only; never run on an existing data directory.
 * Generates the supplied chain-88868 genesis independently of the Rust implementation,
 * using Bouncy Castle Keccak and Besu 26.2.0's rocksdbjni version (9.7.3).
 */
import java.io.ByteArrayOutputStream;
import java.math.BigInteger;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.HexFormat;
import java.util.List;
import org.bouncycastle.jcajce.provider.digest.Keccak;
import org.rocksdb.*;

public final class GenerateBonsaiFixture {
    static byte[] hex(String s) { return HexFormat.of().parseHex(s); }
    static String hex(byte[] b) { return "0x" + HexFormat.of().formatHex(b); }
    static byte[] utf8(String s) { return s.getBytes(StandardCharsets.UTF_8); }
    static byte[] hash(byte[] b) { return new Keccak.Digest256().digest(b); }
    static byte[] concat(byte[]... parts) {
        var out = new ByteArrayOutputStream();
        for (var p : parts) out.writeBytes(p);
        return out.toByteArray();
    }
    static byte[] minimal(BigInteger n) {
        if (n.signum() == 0) return new byte[0];
        var b = n.toByteArray();
        return b[0] == 0 ? java.util.Arrays.copyOfRange(b, 1, b.length) : b;
    }
    static byte[] prefix(byte[] payload, boolean list) {
        int base = list ? 0xc0 : 0x80;
        if (!list && payload.length == 1 && (payload[0] & 255) < 128) return payload;
        if (payload.length < 56) return concat(new byte[]{(byte)(base + payload.length)}, payload);
        var len = minimal(BigInteger.valueOf(payload.length));
        return concat(new byte[]{(byte)(base + 55 + len.length)}, len, payload);
    }
    static byte[] bytes(byte[] b) { return prefix(b, false); }
    static byte[] number(long n) { return bytes(minimal(BigInteger.valueOf(n))); }
    static byte[] list(byte[]... items) { return prefix(concat(items), true); }

    public static void main(String[] args) throws Exception {
        if (args.length != 1) throw new IllegalArgumentException("provide a NEW fixture directory");
        var root = Path.of(args[0]).toAbsolutePath();
        if (Files.exists(root)) throw new IllegalArgumentException("refusing to overwrite an existing directory");
        Files.createDirectories(root);
        var emptyTrie = hash(bytes(new byte[0]));
        var emptyCode = hash(new byte[0]);
        var emptyList = list();
        var address = hex("37116841f6dc2a91a1434662dc674b60d8028888");
        var accountHash = hash(address);
        var account = list(number(0), bytes(minimal(new BigInteger("33b2e3c9fd0803ce8000000", 16))), bytes(emptyTrie), bytes(emptyCode));
        var leaf = list(bytes(concat(new byte[]{0x20}, accountHash)), bytes(account));
        var stateRoot = hash(leaf);
        var extra = hex("f83aa00000000000000000000000000000000000000000000000000000000000000000d594fdcb123634e4eed18b65f3b3d63e6276ec567a46c080c0");
        var header = list(bytes(new byte[32]), bytes(hash(emptyList)), bytes(new byte[20]), bytes(stateRoot), bytes(emptyTrie), bytes(emptyTrie), bytes(new byte[256]), number(1), number(0), number(700000000), number(0), number(0), bytes(extra), bytes(hex("63746963616c2062797a616e74696e65206661756c7420746f6c6572616e6365")), bytes(new byte[8]), number(1000000000));
        var blockHash = hash(header);
        var block = list(header, emptyList, emptyList);
        RocksDB.loadLibrary();
        int[] ids = {1,6,7,8,9,10,11};
        var descriptors = new ArrayList<ColumnFamilyDescriptor>();
        descriptors.add(new ColumnFamilyDescriptor(RocksDB.DEFAULT_COLUMN_FAMILY));
        for (int id : ids) descriptors.add(new ColumnFamilyDescriptor(new byte[]{(byte)id}, new ColumnFamilyOptions().setCompressionType(CompressionType.LZ4_COMPRESSION)));
        var handles = new ArrayList<ColumnFamilyHandle>();
        try (var options = new DBOptions().setCreateIfMissing(true).setCreateMissingColumnFamilies(true);
             var db = RocksDB.open(options, root.resolve("database").toString(), descriptors, handles)) {
            var chain = handles.get(1); var accounts = handles.get(2); var trie = handles.get(5); var variables = handles.get(7);
            db.put(chain, concat(new byte[]{2},blockHash), header);
            db.put(chain, concat(new byte[]{3},blockHash), list(emptyList,emptyList));
            db.put(chain, concat(new byte[]{4},blockHash), emptyList);
            db.put(chain, concat(new byte[]{5},new byte[32]), blockHash);
            db.put(accounts,accountHash,account);
            db.put(trie,new byte[0],leaf);
            db.put(trie,utf8("worldRoot"),stateRoot);
            db.put(trie,utf8("worldBlockHash"),blockHash);
            db.put(trie,utf8("flatDbStatus"),new byte[]{1});
            db.put(variables,utf8("chainHeadHash"),blockHash);
            try (var flush = new FlushOptions().setWaitForFlush(true)) { db.flush(flush,handles); }
            for (var handle : handles) handle.close();
        } finally { for (var descriptor : descriptors) descriptor.getOptions().close(); }
        Files.writeString(root.resolve("DATABASE_METADATA.json"),"{\"v2\":{\"format\":\"BONSAI\",\"version\":3}}\n");
        Files.writeString(root.resolve("VERSION_METADATA.json"),"{\"besuVersion\":\"26.2.0\"}\n");
        String reference = "{\n"
            + "  \"fixture_kind\": \"synthetic Java rocksdbjni 9.7.3; not a production Besu snapshot\",\n"
            + "  \"source_profile\": \"Besu e5e9ae21fb0655be1770cb69f68961a68f27d254 / supplied chain 88868 genesis\",\n"
            + "  \"hash_implementation\": \"Bouncy Castle 1.80 Keccak-256; no project Rust code used\",\n"
            + "  \"state_root\": \"" + hex(stateRoot) + "\",\n"
            + "  \"genesis_hash\": \"" + hex(blockHash) + "\",\n"
            + "  \"header_rlp\": \"" + hex(header) + "\",\n"
            + "  \"block_rlp\": \"" + hex(block) + "\"\n}\n";
        Files.writeString(root.resolve("reference.json"),reference);
        System.out.print(reference);
    }
}
