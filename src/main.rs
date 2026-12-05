mod fs;
mod fsck;

use std::io::{self, SeekFrom};

use fs::{
    ContadoresDisco, CuotaUsuario, Disco, Inodo, Tipo, BLOQUE, DIRECTOS, MAX_BLOQUES_ARCHIVO,
    MAX_NOMBRE, MAX_TAM_ARCHIVO, PTRS_INDIRECTO,
};
use fsck::{
    corromper_bloque_duplicado, corromper_bloque_faltante, corromper_bloque_libre_en_uso,
    corromper_enlaces, ejecutar_fsck,
};

fn medir_operaciones(d: &mut Disco) -> io::Result<Vec<(&'static str, ContadoresDisco)>> {
    let mut res = Vec::new();
    let mut buf = [0u8; 64];

    d.resetear_contadores();
    d.mkdir("/a/b/c/sub")?;
    res.push(("mkdir", d.contadores()));

    d.resetear_contadores();
    d.create("/a/b/c/sub/f.txt")?;
    res.push(("create", d.contadores()));

    d.resetear_contadores();
    let fd = d.open("/a/b/c/sub/f.txt")?;
    res.push(("open", d.contadores()));

    d.resetear_contadores();
    d.write(fd, b"Datos de prueba")?;
    res.push(("write (1 bloque)", d.contadores()));

    d.seek(fd, SeekFrom::Start(0))?;
    d.resetear_contadores();
    d.read(fd, &mut buf)?;
    res.push(("read (1 bloque)", d.contadores()));
    d.close(fd)?;

    d.resetear_contadores();
    let _ = d.stat("/a/b/c/sub/f.txt")?;
    res.push(("stat", d.contadores()));

    d.resetear_contadores();
    d.link("/a/b/c/sub/f.txt", "/a/b/c/sub/copia.txt")?;
    res.push(("link", d.contadores()));

    d.resetear_contadores();
    d.unlink("/a/b/c/sub/copia.txt")?;
    res.push(("unlink", d.contadores()));

    d.resetear_contadores();
    d.delete("/a/b/c/sub/f.txt")?;
    res.push(("delete", d.contadores()));

    d.resetear_contadores();
    d.rmdir("/a/b/c/sub")?;
    res.push(("rmdir", d.contadores()));

    Ok(res)
}

fn main() -> io::Result<()> {
    let ruta_disco = "disco.img";
    let mut d = Disco::formatear(ruta_disco, 2048, 64)?;

    // Etapas 1 y 2: disposicion en disco
    println!("--- Etapas 1 y 2: Disposicion en disco ---");
    println!(
        "Bloque: {} bytes | Total bloques: {} | Bloques de datos: {}",
        BLOQUE,
        d.sb.n_bloques,
        d.sb.n_bloques - d.sb.ini_datos
    );
    println!(
        "Inodo: {} bytes | Total inodos: {} | Regiones: sb=0, bitmap={}, inodos={}, bitacora=5, datos={}",
        std::mem::size_of::<Inodo>(),
        d.sb.n_inodos,
        d.sb.ini_bitmap,
        d.sb.ini_inodos,
        d.sb.ini_datos
    );
    ejecutar_fsck(&mut d)?.imprimir();

    // Etapa 3: bloque indirecto, archivo maximo y fragmentacion interna
    println!("\n--- Etapa 3: Asignacion directa + indirecto ---");
    let tam_teorico = (DIRECTOS + PTRS_INDIRECTO) * BLOQUE;
    println!(
        "Capacidad teorica: ({} + {}) * {} = {} bloques = {} bytes ({:.2} MiB)",
        DIRECTOS,
        PTRS_INDIRECTO,
        BLOQUE,
        MAX_BLOQUES_ARCHIVO,
        tam_teorico,
        tam_teorico as f64 / (1024.0 * 1024.0)
    );

    // Archivo que usa bloques directos e indirecto
    d.create("/grande.bin")?;
    let fd_g = d.open("/grande.bin")?;
    let patron: Vec<u8> = (0..60_000usize).map(|i| (i % 251) as u8).collect();
    d.write(fd_g, &patron)?;
    d.seek(fd_g, SeekFrom::Start(0))?;
    let mut leido_g = vec![0u8; patron.len()];
    d.read(fd_g, &mut leido_g)?;
    assert_eq!(leido_g, patron);
    let st_g = d.stat("/grande.bin")?;
    println!(
        "/grande.bin: {} bytes, {} bloques datos, {} bloque indirecto, frag. interna {} B",
        st_g.tam, st_g.bloques_datos, st_g.bloques_indirectos, st_g.fragmentacion_interna
    );
    d.close(fd_g)?;

    // Sobrescribir y verificar que se liberan los bloques anteriores
    let id_g = d.resolver_ruta("/grande.bin")?;
    d.escribir_archivo(id_g, b"Archivo reescrito sin fugas")?;
    let st_g2 = d.stat("/grande.bin")?;
    println!(
        "/grande.bin reescrito: {} bytes, {} bloques totales",
        st_g2.tam, st_g2.bloques_totales
    );

    // Medir el archivo mas grande posible
    d.create("/maximo.bin")?;
    let fd_max = d.open("/maximo.bin")?;
    let bloque_lleno = [0xABu8; BLOQUE];
    let mut tam_medido = 0usize;
    while let Ok(n) = d.write(fd_max, &bloque_lleno) {
        tam_medido += n;
    }
    assert!(d.write(fd_max, &[1u8]).is_err());
    let st_max = d.stat("/maximo.bin")?;
    println!(
        "Archivo maximo medido: {} bytes (teorico: {} bytes, coincide: {}, bloques: {} datos + {} indirecto)",
        tam_medido,
        MAX_TAM_ARCHIVO,
        tam_medido == MAX_TAM_ARCHIVO,
        st_max.bloques_datos,
        st_max.bloques_indirectos
    );
    d.close(fd_max)?;
    d.delete("/maximo.bin")?;

    // Fragmentacion interna observada
    println!("\n--- Fragmentacion interna ---");
    let tamanos = [1usize, 55, 1000, 4096, 4097, 50_000];
    let mut total_util = 0u64;
    let mut total_asignado = 0u64;
    for (i, &tam) in tamanos.iter().enumerate() {
        let ruta = format!("/frag_{}.dat", i);
        let id = d.create(&ruta)?;
        d.escribir_archivo(id, &vec![0x55u8; tam])?;
        let st = d.stat(&ruta)?;
        let asignado = st.bloques_datos as u64 * BLOQUE as u64;
        total_util += st.tam;
        total_asignado += asignado;
        println!(
            "{:<11}: util={:>6} B, asignado={:>6} B, frag={:>4} B ({:>5.1}%)",
            ruta,
            st.tam,
            asignado,
            st.fragmentacion_interna,
            (st.fragmentacion_interna as f64 / asignado as f64) * 100.0
        );
        d.delete(&ruta)?;
    }
    println!(
        "Total: util={} B, asignado={} B, frag={} B ({:.1}%)",
        total_util,
        total_asignado,
        total_asignado - total_util,
        ((total_asignado - total_util) as f64 / total_asignado as f64) * 100.0
    );

    // Etapa 4: directorios y rutas relativas
    println!("\n--- Etapa 4: Directorios y rutas relativas ---");
    d.mkdir("/docs")?;
    d.mkdir("/docs/so")?;
    d.mkdir("/docs/so/t3")?;
    d.cd("/docs/so")?;
    println!("Directorio actual: {}", d.pwd()?);

    d.create("t3/nota.txt")?;
    let fd_n = d.open("./t3/nota.txt")?;
    d.write(fd_n, b"Escrito con ruta relativa")?;
    d.close(fd_n)?;

    d.cd("t3")?;
    let id_rel = d.resolver_ruta("../../so/t3/nota.txt")?;
    println!(
        "pwd={} | Lectura relativa: {}",
        d.pwd()?,
        String::from_utf8_lossy(&d.leer_archivo(id_rel)?)
    );
    d.cd("/")?;

    let nombre_largo = "a".repeat(MAX_NOMBRE + 5);
    println!(
        "Nombre > 28 bytes: {:?}",
        d.create(&format!("/{}", nombre_largo)).err()
    );

    // Etapa 5: operaciones de archivos y directorios
    println!("\n--- Etapa 5: Operaciones ---");
    d.create("/archivo.txt")?;
    let fd = d.open("/archivo.txt")?;
    d.write(fd, b"0123456789ABCDEF")?;
    d.seek(fd, SeekFrom::Start(4))?;
    d.write(fd, b"XXXX")?;
    d.seek(fd, SeekFrom::Start(0))?;
    let mut completo = [0u8; 16];
    d.read(fd, &mut completo)?;
    d.close(fd)?;
    println!("read/write/seek: {}", String::from_utf8_lossy(&completo));

    d.link("/archivo.txt", "/docs/alias.txt")?;
    let st1 = d.stat("/archivo.txt")?;
    println!(
        "stat tras link: inodo={}, tipo={:?}, enlaces={}",
        st1.inodo, st1.tipo, st1.enlaces
    );
    d.unlink("/archivo.txt")?;
    let st2 = d.stat("/docs/alias.txt")?;
    println!(
        "stat tras unlink original: enlaces={}, contenido={}",
        st2.enlaces,
        String::from_utf8_lossy(&d.leer_archivo(st2.inodo)?)
    );
    d.unlink("/docs/alias.txt")?;
    let inodo_libre = d.leer_inodo(st2.inodo)?;
    println!(
        "Inodo {} tras borrar ultimo enlace: tipo={:?}, enlaces={}",
        st2.inodo, inodo_libre.tipo, inodo_libre.enlaces
    );
    assert_eq!(inodo_libre.tipo, Tipo::Libre);

    println!("rmdir no vacio: {:?}", d.rmdir("/docs/so/t3").err());
    d.delete("/docs/so/t3/nota.txt")?;
    d.rmdir("/docs/so/t3")?;
    println!("ls('/docs/so') tras rmdir: {:?}", d.ls("/docs/so")?);

    // Accesos al disco vs 2*c
    println!("\n--- Accesos al disco vs 2*c ---");
    d.mkdir("/a")?;
    d.mkdir("/a/b")?;
    d.mkdir("/a/b/c")?;
    d.create("/a/b/c/d.txt")?;

    println!(
        "{:<15} | {:>2} | {:>4} | {:>12} | {:>12}",
        "Ruta", "c", "2*c", "Sin cache", "Con cache"
    );
    for (c, ruta) in [
        (1, "/a"),
        (2, "/a/b"),
        (3, "/a/b/c"),
        (4, "/a/b/c/d.txt"),
    ] {
        d.habilitar_cache(false);
        d.resetear_contadores();
        d.resolver_ruta(ruta)?;
        let sin_cache = d.contadores().lecturas_fisicas;

        d.habilitar_cache(true);
        d.limpiar_cache();
        d.resetear_contadores();
        d.resolver_ruta(ruta)?;
        let con_cache = d.contadores().lecturas_fisicas;

        println!(
            "{:<15} | {:>2} | {:>4} | {:>10} L | {:>10} L",
            ruta,
            c,
            2 * c,
            sin_cache,
            con_cache
        );
    }

    d.habilitar_cache(false);
    let med_sin = medir_operaciones(&mut d)?;
    d.habilitar_cache(true);
    d.limpiar_cache();
    let med_con = medir_operaciones(&mut d)?;

    println!("\nOperacion        | Sin cache (L/E, tot) | Con cache (L/E, tot)");
    for i in 0..med_sin.len() {
        let (nombre, off) = med_sin[i];
        let (_, on) = med_con[i];
        println!(
            "{:<16} | {:>3} L / {:>2} E (tot {:>2}) | {:>3} L / {:>2} E (tot {:>2})",
            nombre,
            off.lecturas_fisicas,
            off.escrituras_fisicas,
            off.total_fisicos(),
            on.lecturas_fisicas,
            on.escrituras_fisicas,
            on.total_fisicos()
        );
    }

    // Etapa 7: cache, bitacora con remontaje limpio y cuotas
    println!("\n--- Etapa 7: Cache LRU, bitacora y cuotas ---");
    d.stats_cache();

    let id_crash = d.create("/crash.txt")?;
    d.escribir_archivo(id_crash, b"Archivo interrumpido")?;
    d.registrar_bitacora(1, 0, id_crash, "crash.txt")?;
    d.quitar_de_dir(0, "crash.txt")?;
    // Cerrar la instancia antes de remontar para evitar caches duplicadas
    drop(d);

    let mut d = Disco::montar(ruta_disco)?;
    let id_post = d.create("/post_crash.txt")?;
    d.escribir_archivo(id_post, b"Guardado tras recuperacion")?;
    println!(
        "Inodo reciclado tras recuperacion: {} (esperado: {})",
        id_post, id_crash
    );

    drop(d);
    let mut d = Disco::montar(ruta_disco)?;
    let id_verif = d.resolver_ruta("/post_crash.txt")?;
    println!(
        "Verificado tras remontar '/post_crash.txt': {}",
        String::from_utf8_lossy(&d.leer_archivo(id_verif)?)
    );

    d.configurar_cuota(CuotaUsuario {
        uid: 1001,
        bloques_usados: 0,
        suave_bloques: 1,
        duro_bloques: 2,
        inodos_usados: 0,
        suave_inodos: 1,
        duro_inodos: 2,
        advertencias: 1,
    });
    d.iniciar_sesion(1001)?;
    let f1 = d.create("/u1.txt")?;
    d.escribir_archivo(f1, b"Primer bloque")?;
    let f2 = d.create("/u2.txt")?;
    d.escribir_archivo(f2, b"Segundo bloque")?;
    println!("Intento 3 (limite duro): {:?}", d.create("/u3.txt").err());
    d.iniciar_sesion(1001)?;
    println!("Reingreso bloqueado: {:?}", d.iniciar_sesion(1001).err());
    d.iniciar_sesion(0)?;

    // Etapa 6: fsck sobre disco limpio y disco corrompido
    println!("\n--- Etapa 6: Verificacion fsck ---");
    let rep_limpio = ejecutar_fsck(&mut d)?;
    rep_limpio.imprimir();
    assert!(rep_limpio.es_consistente());
    drop(d);

    println!("\nPruebas de corrupcion deliberada:");
    let ruta_corrupto = "disco_corrupto.img";
    {
        let mut dc = Disco::formatear(ruta_corrupto, 128, 32)?;
        let id_a = dc.create("/a.txt")?;
        dc.escribir_archivo(id_a, b"Archivo A")?;
        let id_b = dc.create("/b.txt")?;
        dc.escribir_archivo(id_b, b"Archivo B")?;

        corromper_bloque_faltante(&mut dc, 50)?;
        let dup = corromper_bloque_duplicado(&mut dc, id_a, id_b)?;
        corromper_bloque_libre_en_uso(&mut dc, dup)?;
        corromper_enlaces(&mut dc, id_a, 7)?;

        let rep = ejecutar_fsck(&mut dc)?;
        rep.imprimir();
        assert!(!rep.es_consistente());
    }
    let _ = std::fs::remove_file(ruta_corrupto);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_archivo_indirecto_y_maximo() -> io::Result<()> {
        let ruta = "test_indirecto.img";
        {
            let mut d = Disco::formatear(ruta, 1200, 32)?;
            d.create("/max.bin")?;
            let fd = d.open("/max.bin")?;
            let bloque = [0x42u8; BLOQUE];
            let mut total = 0;
            while let Ok(n) = d.write(fd, &bloque) {
                total += n;
            }
            assert_eq!(total, MAX_TAM_ARCHIVO);
            assert!(d.write(fd, &[1]).is_err());

            d.seek(fd, SeekFrom::End(-16))?;
            let mut cola = [0u8; 16];
            assert_eq!(d.read(fd, &mut cola)?, 16);
            assert_eq!(cola, [0x42u8; 16]);
            d.close(fd)?;

            assert!(ejecutar_fsck(&mut d)?.es_consistente());
            d.delete("/max.bin")?;
            assert!(ejecutar_fsck(&mut d)?.es_consistente());
        }
        let _ = std::fs::remove_file(ruta);
        Ok(())
    }

    #[test]
    fn test_directorio_grande_y_nombres_largos() -> io::Result<()> {
        let ruta = "test_dir_grande.img";
        {
            let mut d = Disco::formatear(ruta, 512, 200)?;
            assert!(d.create(&format!("/{}", "x".repeat(29))).is_err());

            for i in 0..140 {
                d.create(&format!("/f_{:03}.txt", i))?;
            }
            assert_eq!(d.ls("/")?.len(), 142);
            assert!(ejecutar_fsck(&mut d)?.es_consistente());

            for i in 0..140 {
                d.delete(&format!("/f_{:03}.txt", i))?;
            }
            assert_eq!(d.ls("/")?.len(), 2);
            assert!(ejecutar_fsck(&mut d)?.es_consistente());
        }
        let _ = std::fs::remove_file(ruta);
        Ok(())
    }

    #[test]
    fn test_rutas_relativas_y_operaciones() -> io::Result<()> {
        let ruta = "test_etapa5.img";
        {
            let mut d = Disco::formatear(ruta, 256, 32)?;
            d.mkdir("/uno")?;
            d.cd("uno")?;
            assert_eq!(d.pwd()?, "/uno");
            d.mkdir("dos")?;
            d.create("dos/hola.txt")?;

            let fd = d.open("./dos/hola.txt")?;
            d.write(fd, b"abcdef")?;
            d.seek(fd, SeekFrom::Start(2))?;
            d.write(fd, b"ZZ")?;
            d.seek(fd, SeekFrom::Start(0))?;
            let mut buf = [0u8; 6];
            d.read(fd, &mut buf)?;
            assert_eq!(&buf, b"abZZef");
            d.close(fd)?;

            d.link("dos/hola.txt", "../copia.txt")?;
            assert_eq!(d.stat("/copia.txt")?.enlaces, 2);
            d.unlink("dos/hola.txt")?;
            assert_eq!(d.stat("/copia.txt")?.enlaces, 1);

            d.rmdir("dos")?;
            assert!(d.rmdir("/uno").is_err());
            d.cd("..")?;
            d.rmdir("uno")?;
            d.unlink("/copia.txt")?;

            assert!(ejecutar_fsck(&mut d)?.es_consistente());
        }
        let _ = std::fs::remove_file(ruta);
        Ok(())
    }

    #[test]
    fn test_accesos_2c() -> io::Result<()> {
        let ruta = "test_2c.img";
        {
            let mut d = Disco::formatear(ruta, 256, 32)?;
            d.mkdir("/a")?;
            d.mkdir("/a/b")?;
            d.mkdir("/a/b/c")?;
            d.create("/a/b/c/d")?;

            d.habilitar_cache(false);
            for (c, ruta_p) in [(1, "/a"), (2, "/a/b"), (3, "/a/b/c"), (4, "/a/b/c/d")] {
                d.resetear_contadores();
                d.resolver_ruta(ruta_p)?;
                assert_eq!(d.contadores().lecturas_fisicas, 2 * c);
            }
        }
        let _ = std::fs::remove_file(ruta);
        Ok(())
    }

    #[test]
    fn test_fsck_corrupciones() -> io::Result<()> {
        let ruta = "test_fsck.img";
        {
            let mut d = Disco::formatear(ruta, 128, 32)?;
            let id1 = d.create("/f1.txt")?;
            d.escribir_archivo(id1, b"datos 1")?;
            let id2 = d.create("/f2.txt")?;
            d.escribir_archivo(id2, b"datos 2")?;

            corromper_bloque_faltante(&mut d, 40)?;
            let dup = corromper_bloque_duplicado(&mut d, id1, id2)?;
            corromper_bloque_libre_en_uso(&mut d, dup)?;
            corromper_enlaces(&mut d, id1, 9)?;

            let rep = ejecutar_fsck(&mut d)?;
            assert!(!rep.es_consistente());
            assert!(rep.bloques_faltantes.contains(&40));
            assert!(rep.bloques_duplicados.contains(&(dup, 2)));
            assert!(rep.bloques_libres_en_uso.contains(&dup));
            assert!(rep
                .vinculos_erroneos
                .iter()
                .any(|e| e.inodo == id1 && e.registrado == 9 && e.encontrado == 1));
        }
        let _ = std::fs::remove_file(ruta);
        Ok(())
    }
}
