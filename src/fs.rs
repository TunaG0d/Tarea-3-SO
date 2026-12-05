use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};

pub const BLOQUE: usize = 4096;
pub const DIRECTOS: usize = 10;
pub const PTRS_INDIRECTO: usize = BLOQUE / 4;
pub const MAX_BLOQUES_ARCHIVO: usize = DIRECTOS + PTRS_INDIRECTO;
pub const MAX_TAM_ARCHIVO: usize = MAX_BLOQUES_ARCHIVO * BLOQUE;

pub const TAM_INODO: usize = 56;
pub const INODOS_POR_BLOQUE: usize = BLOQUE / TAM_INODO;
pub const BLOQUES_TABLA_INODOS: u32 = 3;
pub const MAX_INODOS: u32 = BLOQUES_TABLA_INODOS * INODOS_POR_BLOQUE as u32;

pub const TAM_ENTRADA_DIR: usize = 32;
pub const MAX_NOMBRE: usize = 28;
pub const ENTRADAS_POR_BLOQUE: usize = BLOQUE / TAM_ENTRADA_DIR;

pub const MAGICO: u32 = 0x5346_5253;
pub const BLOQUE_BITACORA: u32 = 5;
pub const INI_BITMAP: u32 = 1;
pub const INI_INODOS: u32 = 2;
pub const INI_DATOS: u32 = 6;

// Dentro del bloque de bitmap: 0..3072 bloques, 3072..4096 inodos
pub const OFFSET_BITMAP_INODOS: usize = 3072;
pub const MAX_BLOQUES_DISCO: u32 = (OFFSET_BITMAP_INODOS * 8) as u32;
pub const CAP_CACHE: usize = 4;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Tipo {
    #[default]
    Libre = 0,
    Archivo = 1,
    Directorio = 2,
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub struct Inodo {
    pub tipo: Tipo,
    pub enlaces: u16,
    pub tam: u64,
    pub directos: [u32; DIRECTOS],
    pub indirecto: u32,
}

impl Inodo {
    pub fn a_bytes(&self) -> [u8; TAM_INODO] {
        let mut b = [0u8; TAM_INODO];
        b[0] = self.tipo as u8;
        b[2..4].copy_from_slice(&self.enlaces.to_le_bytes());
        b[4..12].copy_from_slice(&self.tam.to_le_bytes());
        for i in 0..DIRECTOS {
            let ini = 12 + i * 4;
            b[ini..ini + 4].copy_from_slice(&self.directos[i].to_le_bytes());
        }
        b[52..56].copy_from_slice(&self.indirecto.to_le_bytes());
        b
    }

    pub fn desde_bytes(b: &[u8]) -> Self {
        let tipo = match b[0] {
            1 => Tipo::Archivo,
            2 => Tipo::Directorio,
            _ => Tipo::Libre,
        };
        let enlaces = u16::from_le_bytes(b[2..4].try_into().unwrap());
        let tam = u64::from_le_bytes(b[4..12].try_into().unwrap());
        let mut directos = [0u32; DIRECTOS];
        for i in 0..DIRECTOS {
            let ini = 12 + i * 4;
            directos[i] = u32::from_le_bytes(b[ini..ini + 4].try_into().unwrap());
        }
        let indirecto = u32::from_le_bytes(b[52..56].try_into().unwrap());
        Self {
            tipo,
            enlaces,
            tam,
            directos,
            indirecto,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Superbloque {
    pub magico: u32,
    pub n_bloques: u32,
    pub n_inodos: u32,
    pub ini_bitmap: u32,
    pub ini_inodos: u32,
    pub ini_datos: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ContadoresDisco {
    pub lecturas_fisicas: u64,
    pub escrituras_fisicas: u64,
    pub lecturas_logicas: u64,
    pub escrituras_logicas: u64,
    pub cache_aciertos: u64,
    pub cache_fallos: u64,
}

impl ContadoresDisco {
    pub fn total_fisicos(&self) -> u64 {
        self.lecturas_fisicas + self.escrituras_fisicas
    }

    pub fn tasa_acierto(&self) -> f64 {
        let total = self.cache_aciertos + self.cache_fallos;
        if total > 0 {
            (self.cache_aciertos as f64 / total as f64) * 100.0
        } else {
            0.0
        }
    }
}

#[derive(Clone, Debug)]
pub struct CuotaUsuario {
    pub uid: u32,
    pub bloques_usados: u32,
    pub suave_bloques: u32,
    pub duro_bloques: u32,
    pub inodos_usados: u32,
    pub suave_inodos: u32,
    pub duro_inodos: u32,
    pub advertencias: u32,
}

#[derive(Clone, Debug)]
pub struct StatInfo {
    pub inodo: u32,
    pub tipo: Tipo,
    pub enlaces: u16,
    pub tam: u64,
    pub bloques_datos: u32,
    pub bloques_indirectos: u32,
    pub bloques_totales: u32,
    pub fragmentacion_interna: u64,
}

#[derive(Clone, Copy, Debug)]
struct ArchivoAbierto {
    inodo: u32,
    offset: u64,
}

fn error_invalido(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

pub struct Disco {
    f: File,
    pub sb: Superbloque,
    dir_actual: u32,
    tabla_fd: Vec<Option<ArchivoAbierto>>,
    cache: Vec<(u32, [u8; BLOQUE])>,
    cache_habilitada: bool,
    contadores: ContadoresDisco,
    uid_actual: u32,
    cuotas: Vec<CuotaUsuario>,
}

impl Disco {
    // Crea y formatea una nueva imagen de disco
    pub fn formatear(ruta: &str, n_bloques: u32, n_inodos: u32) -> io::Result<Self> {
        if n_bloques <= INI_DATOS + 1 || n_bloques > MAX_BLOQUES_DISCO {
            return Err(error_invalido("Cantidad de bloques fuera de rango"));
        }
        if n_inodos < 2 || n_inodos > MAX_INODOS {
            return Err(error_invalido("Cantidad de inodos fuera de rango"));
        }

        let f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(ruta)?;
        f.set_len(n_bloques as u64 * BLOQUE as u64)?;

        let sb = Superbloque {
            magico: MAGICO,
            n_bloques,
            n_inodos,
            ini_bitmap: INI_BITMAP,
            ini_inodos: INI_INODOS,
            ini_datos: INI_DATOS,
        };

        let mut d = Disco {
            f,
            sb,
            dir_actual: 0,
            tabla_fd: Vec::new(),
            cache: Vec::with_capacity(CAP_CACHE),
            cache_habilitada: true,
            contadores: ContadoresDisco::default(),
            uid_actual: 0,
            cuotas: Vec::new(),
        };

        // Bloque 0: superbloque
        let mut bloque_sb = [0u8; BLOQUE];
        bloque_sb[0..4].copy_from_slice(&sb.magico.to_le_bytes());
        bloque_sb[4..8].copy_from_slice(&sb.n_bloques.to_le_bytes());
        bloque_sb[8..12].copy_from_slice(&sb.n_inodos.to_le_bytes());
        bloque_sb[12..16].copy_from_slice(&sb.ini_bitmap.to_le_bytes());
        bloque_sb[16..20].copy_from_slice(&sb.ini_inodos.to_le_bytes());
        bloque_sb[20..24].copy_from_slice(&sb.ini_datos.to_le_bytes());
        d.escribir(0, &bloque_sb)?;

        // Bloque 1: bitmap de bloques e inodos
        let mut bloque_bitmap = [0u8; BLOQUE];
        for b in 0..sb.ini_datos {
            marcar_bit(&mut bloque_bitmap[0..OFFSET_BITMAP_INODOS], b);
        }
        let bloque_raiz = tomar_bit(&mut bloque_bitmap[0..OFFSET_BITMAP_INODOS], sb.n_bloques)
            .ok_or_else(|| io::Error::new(io::ErrorKind::StorageFull, "Sin bloques para raiz"))?;
        marcar_bit(&mut bloque_bitmap[OFFSET_BITMAP_INODOS..], 0);
        d.escribir(sb.ini_bitmap, &bloque_bitmap)?;

        // Limpiar tabla de inodos y bitacora
        let cero = [0u8; BLOQUE];
        for i in 0..BLOQUES_TABLA_INODOS {
            d.escribir(sb.ini_inodos + i, &cero)?;
        }
        d.escribir(BLOQUE_BITACORA, &cero)?;

        // Inodo 0: directorio raiz
        let mut directos_raiz = [0u32; DIRECTOS];
        directos_raiz[0] = bloque_raiz;
        let inodo_raiz = Inodo {
            tipo: Tipo::Directorio,
            enlaces: 2,
            tam: (2 * TAM_ENTRADA_DIR) as u64,
            directos: directos_raiz,
            indirecto: 0,
        };
        d.escribir_inodo(0, &inodo_raiz)?;

        // Entradas iniciales '.' y '..' de la raiz
        let mut bloque_raiz_datos = [0u8; BLOQUE];
        bloque_raiz_datos[0..1].copy_from_slice(b".");
        bloque_raiz_datos[28..32].copy_from_slice(&0u32.to_le_bytes());
        bloque_raiz_datos[32..34].copy_from_slice(b"..");
        bloque_raiz_datos[60..64].copy_from_slice(&0u32.to_le_bytes());
        d.escribir(bloque_raiz, &bloque_raiz_datos)?;

        Ok(d)
    }

    // Abre un disco existente y recupera la bitacora si quedo algo pendiente
    pub fn montar(ruta: &str) -> io::Result<Self> {
        let mut f = OpenOptions::new().read(true).write(true).open(ruta)?;
        let mut bloque = [0u8; BLOQUE];
        f.seek(SeekFrom::Start(0))?;
        f.read_exact(&mut bloque)?;

        let sb = Superbloque {
            magico: u32::from_le_bytes(bloque[0..4].try_into().unwrap()),
            n_bloques: u32::from_le_bytes(bloque[4..8].try_into().unwrap()),
            n_inodos: u32::from_le_bytes(bloque[8..12].try_into().unwrap()),
            ini_bitmap: u32::from_le_bytes(bloque[12..16].try_into().unwrap()),
            ini_inodos: u32::from_le_bytes(bloque[16..20].try_into().unwrap()),
            ini_datos: u32::from_le_bytes(bloque[20..24].try_into().unwrap()),
        };

        if sb.magico != MAGICO {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Superbloque invalido",
            ));
        }

        let mut disco = Disco {
            f,
            sb,
            dir_actual: 0,
            tabla_fd: Vec::new(),
            cache: Vec::with_capacity(CAP_CACHE),
            cache_habilitada: true,
            contadores: ContadoresDisco::default(),
            uid_actual: 0,
            cuotas: Vec::new(),
        };
        disco.recuperar_bitacora()?;
        Ok(disco)
    }

    // Lectura de bloque de 4 KiB con soporte de cache LRU
    pub fn leer(&mut self, n: u32, buf: &mut [u8; BLOQUE]) -> io::Result<()> {
        if n >= self.sb.n_bloques {
            return Err(error_invalido("Bloque fuera de rango"));
        }

        self.contadores.lecturas_logicas += 1;

        if self.cache_habilitada {
            if let Some(idx) = self.cache.iter().position(|(id, _)| *id == n) {
                self.contadores.cache_aciertos += 1;
                let entrada = self.cache.remove(idx);
                buf.copy_from_slice(&entrada.1);
                self.cache.insert(0, entrada);
                return Ok(());
            }
            self.contadores.cache_fallos += 1;
        }

        self.contadores.lecturas_fisicas += 1;
        self.f.seek(SeekFrom::Start(n as u64 * BLOQUE as u64))?;
        self.f.read_exact(buf)?;

        if self.cache_habilitada {
            if self.cache.len() == CAP_CACHE {
                self.cache.pop();
            }
            self.cache.insert(0, (n, *buf));
        }

        Ok(())
    }

    // Escritura de bloque de 4 KiB
    pub fn escribir(&mut self, n: u32, buf: &[u8; BLOQUE]) -> io::Result<()> {
        if n >= self.sb.n_bloques {
            return Err(error_invalido("Bloque fuera de rango"));
        }

        self.contadores.escrituras_logicas += 1;
        self.contadores.escrituras_fisicas += 1;
        self.f.seek(SeekFrom::Start(n as u64 * BLOQUE as u64))?;
        self.f.write_all(buf)?;

        if self.cache_habilitada {
            if let Some(idx) = self.cache.iter().position(|(id, _)| *id == n) {
                self.cache.remove(idx);
                self.cache.insert(0, (n, *buf));
            }
        }

        Ok(())
    }

    pub fn habilitar_cache(&mut self, habilitar: bool) {
        self.cache_habilitada = habilitar;
        if !habilitar {
            self.cache.clear();
        }
    }

    pub fn limpiar_cache(&mut self) {
        self.cache.clear();
    }

    pub fn resetear_contadores(&mut self) {
        self.contadores = ContadoresDisco::default();
    }

    pub fn contadores(&self) -> ContadoresDisco {
        self.contadores
    }

    pub fn stats_cache(&self) {
        let c = self.contadores;
        println!(
            "Cache LRU -> Aciertos: {}, Fallos: {}, Tasa: {:.1}% | Disco fisico: {} L / {} E",
            c.cache_aciertos,
            c.cache_fallos,
            c.tasa_acierto(),
            c.lecturas_fisicas,
            c.escrituras_fisicas
        );
    }

    pub fn leer_inodo(&mut self, n: u32) -> io::Result<Inodo> {
        if n >= self.sb.n_inodos {
            return Err(error_invalido("Inodo fuera de rango"));
        }
        let bloque_idx = self.sb.ini_inodos + (n / INODOS_POR_BLOQUE as u32);
        let offset = (n as usize % INODOS_POR_BLOQUE) * TAM_INODO;
        let mut buf = [0u8; BLOQUE];
        self.leer(bloque_idx, &mut buf)?;
        Ok(Inodo::desde_bytes(&buf[offset..offset + TAM_INODO]))
    }

    pub fn escribir_inodo(&mut self, n: u32, inodo: &Inodo) -> io::Result<()> {
        if n >= self.sb.n_inodos {
            return Err(error_invalido("Inodo fuera de rango"));
        }
        let bloque_idx = self.sb.ini_inodos + (n / INODOS_POR_BLOQUE as u32);
        let offset = (n as usize % INODOS_POR_BLOQUE) * TAM_INODO;
        let mut buf = [0u8; BLOQUE];
        self.leer(bloque_idx, &mut buf)?;
        buf[offset..offset + TAM_INODO].copy_from_slice(&inodo.a_bytes());
        self.escribir(bloque_idx, &buf)
    }

    fn liberar_inodo_bitmap(&mut self, n_inodo: u32) -> io::Result<()> {
        let mut bm = [0u8; BLOQUE];
        self.leer(self.sb.ini_bitmap, &mut bm)?;
        liberar_bit(&mut bm[OFFSET_BITMAP_INODOS..], n_inodo);
        self.escribir(self.sb.ini_bitmap, &bm)
    }

    fn asignar_bloque_datos(&mut self) -> io::Result<u32> {
        self.verificar_y_sumar_bloque()?;
        let mut bm = [0u8; BLOQUE];
        self.leer(self.sb.ini_bitmap, &mut bm)?;
        let b = match tomar_bit(&mut bm[0..OFFSET_BITMAP_INODOS], self.sb.n_bloques) {
            Some(b) => b,
            None => {
                self.descontar_cuota(1, 0);
                return Err(io::Error::new(io::ErrorKind::StorageFull, "Disco lleno"));
            }
        };
        self.escribir(self.sb.ini_bitmap, &bm)?;
        let cero = [0u8; BLOQUE];
        self.escribir(b, &cero)?;
        Ok(b)
    }

    fn liberar_bloque_datos(&mut self, b: u32) -> io::Result<()> {
        if b < self.sb.ini_datos || b >= self.sb.n_bloques {
            return Ok(());
        }
        let mut bm = [0u8; BLOQUE];
        self.leer(self.sb.ini_bitmap, &mut bm)?;
        liberar_bit(&mut bm[0..OFFSET_BITMAP_INODOS], b);
        self.escribir(self.sb.ini_bitmap, &bm)?;
        self.descontar_cuota(1, 0);
        Ok(())
    }

    // Traduce un indice logico de bloque a su bloque fisico (directos o indirecto)
    pub fn obtener_bloque_logico(
        &mut self,
        inodo: &Inodo,
        idx_logico: u32,
    ) -> io::Result<Option<u32>> {
        let idx = idx_logico as usize;
        if idx < DIRECTOS {
            if inodo.directos[idx] != 0 {
                return Ok(Some(inodo.directos[idx]));
            }
            return Ok(None);
        }
        if idx < MAX_BLOQUES_ARCHIVO {
            if inodo.indirecto == 0 {
                return Ok(None);
            }
            let mut buf_ind = [0u8; BLOQUE];
            self.leer(inodo.indirecto, &mut buf_ind)?;
            let off = (idx - DIRECTOS) * 4;
            let b = u32::from_le_bytes(buf_ind[off..off + 4].try_into().unwrap());
            if b != 0 {
                return Ok(Some(b));
            }
        }
        Ok(None)
    }

    // Devuelve el bloque fisico para idx_logico, asignandolo si no existe
    fn asegurar_bloque_logico(&mut self, inodo: &mut Inodo, idx_logico: u32) -> io::Result<u32> {
        if let Some(b) = self.obtener_bloque_logico(inodo, idx_logico)? {
            return Ok(b);
        }

        let idx = idx_logico as usize;
        if idx >= MAX_BLOQUES_ARCHIVO {
            return Err(error_invalido("Tamano maximo de archivo alcanzado"));
        }

        if idx < DIRECTOS {
            let b = self.asignar_bloque_datos()?;
            inodo.directos[idx] = b;
            return Ok(b);
        }

        // Asignar bloque indirecto si todavia no existe
        let mut creo_indirecto = false;
        if inodo.indirecto == 0 {
            inodo.indirecto = self.asignar_bloque_datos()?;
            creo_indirecto = true;
        }

        let b_datos = match self.asignar_bloque_datos() {
            Ok(b) => b,
            Err(e) => {
                if creo_indirecto {
                    let b_ind = inodo.indirecto;
                    inodo.indirecto = 0;
                    let _ = self.liberar_bloque_datos(b_ind);
                }
                return Err(e);
            }
        };

        let mut buf_ind = [0u8; BLOQUE];
        self.leer(inodo.indirecto, &mut buf_ind)?;
        let off = (idx - DIRECTOS) * 4;
        buf_ind[off..off + 4].copy_from_slice(&b_datos.to_le_bytes());
        self.escribir(inodo.indirecto, &buf_ind)?;
        Ok(b_datos)
    }

    fn liberar_todos_bloques_inodo(&mut self, inodo: &mut Inodo) -> io::Result<()> {
        let mut a_liberar = Vec::new();

        for i in 0..DIRECTOS {
            if inodo.directos[i] != 0 {
                a_liberar.push(inodo.directos[i]);
                inodo.directos[i] = 0;
            }
        }

        if inodo.indirecto != 0 {
            let b_ind = inodo.indirecto;
            let mut buf_ind = [0u8; BLOQUE];
            if self.leer(b_ind, &mut buf_ind).is_ok() {
                for i in 0..PTRS_INDIRECTO {
                    let off = i * 4;
                    let b = u32::from_le_bytes(buf_ind[off..off + 4].try_into().unwrap());
                    if b != 0 {
                        a_liberar.push(b);
                    }
                }
            }
            a_liberar.push(b_ind);
            inodo.indirecto = 0;
        }

        if !a_liberar.is_empty() {
            let mut bm = [0u8; BLOQUE];
            self.leer(self.sb.ini_bitmap, &mut bm)?;
            for &b in &a_liberar {
                if b >= self.sb.ini_datos && b < self.sb.n_bloques {
                    liberar_bit(&mut bm[0..OFFSET_BITMAP_INODOS], b);
                }
            }
            self.escribir(self.sb.ini_bitmap, &bm)?;
            self.descontar_cuota(a_liberar.len() as u32, 0);
        }

        inodo.tam = 0;
        Ok(())
    }

    fn liberar_bloque_logico(&mut self, inodo: &mut Inodo, idx_logico: u32) -> io::Result<()> {
        let idx = idx_logico as usize;
        if idx < DIRECTOS {
            let b = inodo.directos[idx];
            if b != 0 {
                inodo.directos[idx] = 0;
                self.liberar_bloque_datos(b)?;
            }
            return Ok(());
        }

        if idx < MAX_BLOQUES_ARCHIVO && inodo.indirecto != 0 {
            let mut buf_ind = [0u8; BLOQUE];
            self.leer(inodo.indirecto, &mut buf_ind)?;
            let off = (idx - DIRECTOS) * 4;
            let b = u32::from_le_bytes(buf_ind[off..off + 4].try_into().unwrap());
            if b != 0 {
                buf_ind[off..off + 4].fill(0);
                self.escribir(inodo.indirecto, &buf_ind)?;
                self.liberar_bloque_datos(b)?;
            }
            if buf_ind.iter().all(|&x| x == 0) {
                let b_ind = inodo.indirecto;
                inodo.indirecto = 0;
                self.liberar_bloque_datos(b_ind)?;
            }
        }
        Ok(())
    }

    pub fn contar_bloques_inodo(&mut self, inodo: &Inodo) -> io::Result<(u32, u32)> {
        let mut datos = 0u32;
        for &b in &inodo.directos {
            if b != 0 {
                datos += 1;
            }
        }
        let mut ind = 0u32;
        if inodo.indirecto != 0 {
            ind = 1;
            let mut buf_ind = [0u8; BLOQUE];
            self.leer(inodo.indirecto, &mut buf_ind)?;
            for i in 0..PTRS_INDIRECTO {
                let off = i * 4;
                let b = u32::from_le_bytes(buf_ind[off..off + 4].try_into().unwrap());
                if b != 0 {
                    datos += 1;
                }
            }
        }
        Ok((datos, ind))
    }

    // Validacion de nombres de archivo y directorio
    fn validar_nombre(nombre: &str) -> io::Result<()> {
        if nombre.is_empty() {
            return Err(error_invalido("Nombre vacio"));
        }
        if nombre.len() > MAX_NOMBRE {
            return Err(error_invalido("Nombre supera el maximo de 28 bytes"));
        }
        if nombre.contains('/') || nombre.contains('\0') || nombre == "." || nombre == ".." {
            return Err(error_invalido("Nombre invalido"));
        }
        Ok(())
    }

    pub fn buscar_en_dir(&mut self, dir_inodo: u32, nombre: &str) -> io::Result<Option<u32>> {
        let inodo = self.leer_inodo(dir_inodo)?;
        if inodo.tipo != Tipo::Directorio {
            return Err(error_invalido("No es un directorio"));
        }

        let n_entradas = (inodo.tam as usize) / TAM_ENTRADA_DIR;
        let n_bloques = (n_entradas + ENTRADAS_POR_BLOQUE - 1) / ENTRADAS_POR_BLOQUE;
        let mut buf = [0u8; BLOQUE];

        for b_idx in 0..n_bloques {
            let bloque_fis = match self.obtener_bloque_logico(&inodo, b_idx as u32)? {
                Some(b) => b,
                None => continue,
            };
            self.leer(bloque_fis, &mut buf)?;
            let restantes = n_entradas - b_idx * ENTRADAS_POR_BLOQUE;
            let limite = restantes.min(ENTRADAS_POR_BLOQUE);
            for i in 0..limite {
                let pos = i * TAM_ENTRADA_DIR;
                let actual = std::str::from_utf8(&buf[pos..pos + MAX_NOMBRE])
                    .unwrap_or("")
                    .trim_end_matches('\0');
                if actual == nombre {
                    let id = u32::from_le_bytes(buf[pos + 28..pos + 32].try_into().unwrap());
                    return Ok(Some(id));
                }
            }
        }
        Ok(None)
    }

    pub fn listar_dir_inodo(&mut self, dir_inodo: u32) -> io::Result<Vec<(String, u32)>> {
        let inodo = self.leer_inodo(dir_inodo)?;
        if inodo.tipo != Tipo::Directorio {
            return Err(error_invalido("No es un directorio"));
        }

        let mut entradas = Vec::new();
        let n_entradas = (inodo.tam as usize) / TAM_ENTRADA_DIR;
        let n_bloques = (n_entradas + ENTRADAS_POR_BLOQUE - 1) / ENTRADAS_POR_BLOQUE;
        let mut buf = [0u8; BLOQUE];

        for b_idx in 0..n_bloques {
            let bloque_fis = match self.obtener_bloque_logico(&inodo, b_idx as u32)? {
                Some(b) => b,
                None => continue,
            };
            self.leer(bloque_fis, &mut buf)?;
            let restantes = n_entradas - b_idx * ENTRADAS_POR_BLOQUE;
            let limite = restantes.min(ENTRADAS_POR_BLOQUE);
            for i in 0..limite {
                let pos = i * TAM_ENTRADA_DIR;
                let nombre = std::str::from_utf8(&buf[pos..pos + MAX_NOMBRE])
                    .unwrap_or("")
                    .trim_end_matches('\0')
                    .to_string();
                let id = u32::from_le_bytes(buf[pos + 28..pos + 32].try_into().unwrap());
                entradas.push((nombre, id));
            }
        }
        Ok(entradas)
    }

    fn agregar_en_dir(&mut self, dir_inodo: u32, nombre: &str, nuevo_inodo: u32) -> io::Result<()> {
        Self::validar_nombre(nombre)?;
        let mut inodo = self.leer_inodo(dir_inodo)?;
        if inodo.tipo != Tipo::Directorio {
            return Err(error_invalido("No es un directorio"));
        }

        let n_entradas = (inodo.tam as usize) / TAM_ENTRADA_DIR;
        if n_entradas >= MAX_BLOQUES_ARCHIVO * ENTRADAS_POR_BLOQUE {
            return Err(io::Error::new(io::ErrorKind::StorageFull, "Directorio lleno"));
        }

        let b_idx = (n_entradas / ENTRADAS_POR_BLOQUE) as u32;
        let pos = (n_entradas % ENTRADAS_POR_BLOQUE) * TAM_ENTRADA_DIR;
        let bloque_fis = self.asegurar_bloque_logico(&mut inodo, b_idx)?;

        let mut buf = [0u8; BLOQUE];
        self.leer(bloque_fis, &mut buf)?;
        buf[pos..pos + TAM_ENTRADA_DIR].fill(0);
        let bytes = nombre.as_bytes();
        buf[pos..pos + bytes.len()].copy_from_slice(bytes);
        buf[pos + 28..pos + 32].copy_from_slice(&nuevo_inodo.to_le_bytes());
        self.escribir(bloque_fis, &buf)?;

        inodo.tam += TAM_ENTRADA_DIR as u64;
        self.escribir_inodo(dir_inodo, &inodo)
    }

    pub fn quitar_de_dir(&mut self, dir_inodo: u32, nombre: &str) -> io::Result<u32> {
        Self::validar_nombre(nombre)?;
        let mut dir = self.leer_inodo(dir_inodo)?;
        if dir.tipo != Tipo::Directorio {
            return Err(error_invalido("No es un directorio"));
        }

        let n_entradas = (dir.tam as usize) / TAM_ENTRADA_DIR;
        if n_entradas == 0 {
            return Err(io::Error::new(io::ErrorKind::NotFound, "No encontrado"));
        }

        let n_bloques = (n_entradas + ENTRADAS_POR_BLOQUE - 1) / ENTRADAS_POR_BLOQUE;
        let mut buf = [0u8; BLOQUE];

        for b_idx in 0..n_bloques {
            let bloque_fis = match self.obtener_bloque_logico(&dir, b_idx as u32)? {
                Some(b) => b,
                None => continue,
            };
            self.leer(bloque_fis, &mut buf)?;
            let restantes = n_entradas - b_idx * ENTRADAS_POR_BLOQUE;
            let limite = restantes.min(ENTRADAS_POR_BLOQUE);

            for i in 0..limite {
                let pos = i * TAM_ENTRADA_DIR;
                let actual = std::str::from_utf8(&buf[pos..pos + MAX_NOMBRE])
                    .unwrap_or("")
                    .trim_end_matches('\0');
                if actual == nombre {
                    let id_borrado =
                        u32::from_le_bytes(buf[pos + 28..pos + 32].try_into().unwrap());

                    // Reemplazar la entrada borrada con la ultima entrada del directorio
                    let ultima_idx = n_entradas - 1;
                    let ult_b_idx = ultima_idx / ENTRADAS_POR_BLOQUE;
                    let ult_pos = (ultima_idx % ENTRADAS_POR_BLOQUE) * TAM_ENTRADA_DIR;

                    if ult_b_idx == b_idx {
                        let mut ultima = [0u8; TAM_ENTRADA_DIR];
                        ultima.copy_from_slice(&buf[ult_pos..ult_pos + TAM_ENTRADA_DIR]);
                        buf[pos..pos + TAM_ENTRADA_DIR].copy_from_slice(&ultima);
                        buf[ult_pos..ult_pos + TAM_ENTRADA_DIR].fill(0);
                        self.escribir(bloque_fis, &buf)?;
                    } else {
                        let ult_bloque_fis = self
                            .obtener_bloque_logico(&dir, ult_b_idx as u32)?
                            .ok_or_else(|| {
                                io::Error::new(io::ErrorKind::InvalidData, "Bloque faltante")
                            })?;
                        let mut buf_ult = [0u8; BLOQUE];
                        self.leer(ult_bloque_fis, &mut buf_ult)?;

                        let mut ultima = [0u8; TAM_ENTRADA_DIR];
                        ultima.copy_from_slice(&buf_ult[ult_pos..ult_pos + TAM_ENTRADA_DIR]);
                        buf[pos..pos + TAM_ENTRADA_DIR].copy_from_slice(&ultima);
                        buf_ult[ult_pos..ult_pos + TAM_ENTRADA_DIR].fill(0);

                        self.escribir(bloque_fis, &buf)?;
                        self.escribir(ult_bloque_fis, &buf_ult)?;
                    }

                    dir.tam -= TAM_ENTRADA_DIR as u64;
                    if ult_pos == 0 && ult_b_idx > 0 {
                        self.liberar_bloque_logico(&mut dir, ult_b_idx as u32)?;
                    }
                    self.escribir_inodo(dir_inodo, &dir)?;
                    return Ok(id_borrado);
                }
            }
        }

        Err(io::Error::new(io::ErrorKind::NotFound, "No encontrado"))
    }

    // Resuelve rutas absolutas y relativas desde el directorio actual
    pub fn resolver_ruta(&mut self, ruta: &str) -> io::Result<u32> {
        if ruta.is_empty() {
            return Err(error_invalido("Ruta vacia"));
        }

        let mut actual = if ruta.starts_with('/') {
            0
        } else {
            self.dir_actual
        };

        for parte in ruta.split('/') {
            if parte.is_empty() {
                continue;
            }
            actual = self
                .buscar_en_dir(actual, parte)?
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Ruta no encontrada"))?;
        }
        Ok(actual)
    }

    fn resolver_padre_y_nombre(&mut self, ruta: &str) -> io::Result<(u32, String)> {
        let limpia = ruta.trim_end_matches('/');
        if limpia.is_empty() {
            return Err(error_invalido("Operacion invalida sobre raiz"));
        }

        let (padre, nombre) = match limpia.rfind('/') {
            None => (self.dir_actual, limpia),
            Some(0) => (0, &limpia[1..]),
            Some(pos) => (self.resolver_ruta(&limpia[..pos])?, &limpia[pos + 1..]),
        };

        Self::validar_nombre(nombre)?;
        let inodo_padre = self.leer_inodo(padre)?;
        if inodo_padre.tipo != Tipo::Directorio {
            return Err(error_invalido("El padre no es un directorio"));
        }

        Ok((padre, nombre.to_string()))
    }

    pub fn cd(&mut self, ruta: &str) -> io::Result<()> {
        let destino = self.resolver_ruta(ruta)?;
        let inodo = self.leer_inodo(destino)?;
        if inodo.tipo != Tipo::Directorio {
            return Err(error_invalido("El destino no es un directorio"));
        }
        self.dir_actual = destino;
        Ok(())
    }

    pub fn pwd(&mut self) -> io::Result<String> {
        if self.dir_actual == 0 {
            return Ok("/".to_string());
        }
        let mut partes = Vec::new();
        let mut actual = self.dir_actual;

        for _ in 0..self.sb.n_inodos {
            if actual == 0 {
                break;
            }
            let padre = self
                .buscar_en_dir(actual, "..")?
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Falta '..'"))?;
            let entradas = self.listar_dir_inodo(padre)?;
            let mut encontrado = None;
            for (nom, id) in entradas {
                if id == actual && nom != "." && nom != ".." {
                    encontrado = Some(nom);
                    break;
                }
            }
            let nombre = encontrado.ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "Directorio no hallado en padre")
            })?;
            partes.push(nombre);
            actual = padre;
        }
        partes.reverse();
        Ok(format!("/{}", partes.join("/")))
    }

    // Operaciones de directorios y archivos
    pub fn mkdir(&mut self, ruta: &str) -> io::Result<u32> {
        let (dir_padre, nombre) = self.resolver_padre_y_nombre(ruta)?;
        self.crear_dir(dir_padre, &nombre)
    }

    pub fn crear_dir(&mut self, dir_padre: u32, nombre: &str) -> io::Result<u32> {
        Self::validar_nombre(nombre)?;
        if self.buscar_en_dir(dir_padre, nombre)?.is_some() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "Ya existe"));
        }

        self.verificar_y_sumar_inodo()?;
        if let Err(e) = self.verificar_y_sumar_bloque() {
            self.descontar_cuota(0, 1);
            return Err(e);
        }

        let mut bm = [0u8; BLOQUE];
        self.leer(self.sb.ini_bitmap, &mut bm)?;
        let nuevo_inodo = match tomar_bit(&mut bm[OFFSET_BITMAP_INODOS..], self.sb.n_inodos) {
            Some(id) => id,
            None => {
                self.descontar_cuota(1, 1);
                return Err(io::Error::new(io::ErrorKind::StorageFull, "Sin inodos"));
            }
        };
        let bloque_datos = match tomar_bit(&mut bm[0..OFFSET_BITMAP_INODOS], self.sb.n_bloques) {
            Some(b) => b,
            None => {
                self.descontar_cuota(1, 1);
                return Err(io::Error::new(io::ErrorKind::StorageFull, "Sin bloques"));
            }
        };
        self.escribir(self.sb.ini_bitmap, &bm)?;

        let mut buf_dir = [0u8; BLOQUE];
        buf_dir[0..1].copy_from_slice(b".");
        buf_dir[28..32].copy_from_slice(&nuevo_inodo.to_le_bytes());
        buf_dir[32..34].copy_from_slice(b"..");
        buf_dir[60..64].copy_from_slice(&dir_padre.to_le_bytes());
        self.escribir(bloque_datos, &buf_dir)?;

        let mut directos = [0u32; DIRECTOS];
        directos[0] = bloque_datos;
        let mut inodo = Inodo {
            tipo: Tipo::Directorio,
            enlaces: 2,
            tam: (2 * TAM_ENTRADA_DIR) as u64,
            directos,
            indirecto: 0,
        };
        self.escribir_inodo(nuevo_inodo, &inodo)?;

        if let Err(e) = self.agregar_en_dir(dir_padre, nombre, nuevo_inodo) {
            let _ = self.liberar_todos_bloques_inodo(&mut inodo);
            let _ = self.escribir_inodo(nuevo_inodo, &Inodo::default());
            let _ = self.liberar_inodo_bitmap(nuevo_inodo);
            self.descontar_cuota(0, 1);
            return Err(e);
        }

        let mut padre = self.leer_inodo(dir_padre)?;
        padre.enlaces += 1;
        self.escribir_inodo(dir_padre, &padre)?;
        Ok(nuevo_inodo)
    }

    pub fn rmdir(&mut self, ruta: &str) -> io::Result<()> {
        let (dir_padre, nombre) = self.resolver_padre_y_nombre(ruta)?;
        let n_inodo = self
            .buscar_en_dir(dir_padre, &nombre)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Directorio no existe"))?;

        if n_inodo == 0 || n_inodo == self.dir_actual {
            return Err(error_invalido("No se puede eliminar raiz o directorio actual"));
        }

        let mut inodo = self.leer_inodo(n_inodo)?;
        if inodo.tipo != Tipo::Directorio {
            return Err(error_invalido("No es un directorio"));
        }

        let entradas = self.listar_dir_inodo(n_inodo)?;
        for (nom, _) in entradas {
            if nom != "." && nom != ".." {
                return Err(error_invalido("El directorio no esta vacio"));
            }
        }

        self.quitar_de_dir(dir_padre, &nombre)?;
        let mut padre = self.leer_inodo(dir_padre)?;
        padre.enlaces = padre.enlaces.saturating_sub(1);
        self.escribir_inodo(dir_padre, &padre)?;

        self.liberar_todos_bloques_inodo(&mut inodo)?;
        self.escribir_inodo(n_inodo, &Inodo::default())?;
        self.liberar_inodo_bitmap(n_inodo)?;
        self.descontar_cuota(0, 1);
        Ok(())
    }

    pub fn create(&mut self, ruta: &str) -> io::Result<u32> {
        let (dir_padre, nombre) = self.resolver_padre_y_nombre(ruta)?;
        self.crear_archivo(dir_padre, &nombre)
    }

    pub fn crear_archivo(&mut self, dir_padre: u32, nombre: &str) -> io::Result<u32> {
        Self::validar_nombre(nombre)?;
        if self.buscar_en_dir(dir_padre, nombre)?.is_some() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "Ya existe"));
        }

        self.verificar_y_sumar_inodo()?;
        let mut bm = [0u8; BLOQUE];
        self.leer(self.sb.ini_bitmap, &mut bm)?;
        let nuevo_inodo = match tomar_bit(&mut bm[OFFSET_BITMAP_INODOS..], self.sb.n_inodos) {
            Some(id) => id,
            None => {
                self.descontar_cuota(0, 1);
                return Err(io::Error::new(io::ErrorKind::StorageFull, "Sin inodos"));
            }
        };
        self.escribir(self.sb.ini_bitmap, &bm)?;

        let inodo = Inodo {
            tipo: Tipo::Archivo,
            enlaces: 1,
            tam: 0,
            directos: [0; DIRECTOS],
            indirecto: 0,
        };
        self.escribir_inodo(nuevo_inodo, &inodo)?;

        if let Err(e) = self.agregar_en_dir(dir_padre, nombre, nuevo_inodo) {
            let _ = self.escribir_inodo(nuevo_inodo, &Inodo::default());
            let _ = self.liberar_inodo_bitmap(nuevo_inodo);
            self.descontar_cuota(0, 1);
            return Err(e);
        }

        Ok(nuevo_inodo)
    }

    pub fn link(&mut self, ruta_existente: &str, ruta_nuevo_enlace: &str) -> io::Result<()> {
        let n_inodo = self.resolver_ruta(ruta_existente)?;
        let mut inodo = self.leer_inodo(n_inodo)?;
        if inodo.tipo != Tipo::Archivo {
            return Err(error_invalido("Solo se permiten enlaces duros a archivos"));
        }

        let (dir_padre, nombre) = self.resolver_padre_y_nombre(ruta_nuevo_enlace)?;
        if self.buscar_en_dir(dir_padre, &nombre)?.is_some() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "Ya existe"));
        }

        self.agregar_en_dir(dir_padre, &nombre, n_inodo)?;
        inodo.enlaces += 1;
        self.escribir_inodo(n_inodo, &inodo)
    }

    pub fn unlink(&mut self, ruta: &str) -> io::Result<()> {
        let (dir_padre, nombre) = self.resolver_padre_y_nombre(ruta)?;
        self.eliminar_archivo(dir_padre, &nombre)
    }

    pub fn delete(&mut self, ruta: &str) -> io::Result<()> {
        self.unlink(ruta)
    }

    pub fn eliminar_archivo(&mut self, dir_padre: u32, nombre: &str) -> io::Result<()> {
        Self::validar_nombre(nombre)?;
        let n_inodo = self
            .buscar_en_dir(dir_padre, nombre)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Archivo no existe"))?;
        let mut inodo = self.leer_inodo(n_inodo)?;

        if inodo.tipo != Tipo::Archivo {
            return Err(error_invalido("Use rmdir para eliminar directorios"));
        }

        let destruye = inodo.enlaces <= 1;
        if destruye {
            for slot in &self.tabla_fd {
                if let Some(ab) = slot {
                    if ab.inodo == n_inodo {
                        return Err(error_invalido("No se puede eliminar un archivo abierto"));
                    }
                }
            }
            self.registrar_bitacora(1, dir_padre, n_inodo, nombre)?;
        }

        self.quitar_de_dir(dir_padre, nombre)?;
        inodo.enlaces = inodo.enlaces.saturating_sub(1);

        if destruye {
            self.liberar_todos_bloques_inodo(&mut inodo)?;
            self.escribir_inodo(n_inodo, &Inodo::default())?;
            self.liberar_inodo_bitmap(n_inodo)?;
            self.descontar_cuota(0, 1);
            self.registrar_bitacora(0, 0, 0, "")?;
        } else {
            self.escribir_inodo(n_inodo, &inodo)?;
        }

        Ok(())
    }

    fn obtener_fd(&self, fd: usize) -> io::Result<ArchivoAbierto> {
        match self.tabla_fd.get(fd) {
            Some(Some(ab)) => Ok(*ab),
            _ => Err(error_invalido("Descriptor de archivo invalido")),
        }
    }

    pub fn open(&mut self, ruta: &str) -> io::Result<usize> {
        let n_inodo = self.resolver_ruta(ruta)?;
        let inodo = self.leer_inodo(n_inodo)?;
        if inodo.tipo != Tipo::Archivo {
            return Err(error_invalido("No es un archivo regular"));
        }

        let entrada = ArchivoAbierto {
            inodo: n_inodo,
            offset: 0,
        };
        for (i, slot) in self.tabla_fd.iter_mut().enumerate() {
            if slot.is_none() {
                *slot = Some(entrada);
                return Ok(i);
            }
        }
        self.tabla_fd.push(Some(entrada));
        Ok(self.tabla_fd.len() - 1)
    }

    pub fn close(&mut self, fd: usize) -> io::Result<()> {
        self.obtener_fd(fd)?;
        self.tabla_fd[fd] = None;
        Ok(())
    }

    pub fn seek(&mut self, fd: usize, pos: SeekFrom) -> io::Result<u64> {
        let ab = self.obtener_fd(fd)?;
        let inodo = self.leer_inodo(ab.inodo)?;

        let nuevo: i128 = match pos {
            SeekFrom::Start(n) => n as i128,
            SeekFrom::Current(d) => ab.offset as i128 + d as i128,
            SeekFrom::End(d) => inodo.tam as i128 + d as i128,
        };

        if nuevo < 0 || nuevo > MAX_TAM_ARCHIVO as i128 {
            return Err(error_invalido("Posicion de seek fuera de rango"));
        }

        let final_off = nuevo as u64;
        self.tabla_fd[fd].as_mut().unwrap().offset = final_off;
        Ok(final_off)
    }

    pub fn read(&mut self, fd: usize, buf: &mut [u8]) -> io::Result<usize> {
        let ab = self.obtener_fd(fd)?;
        let inodo = self.leer_inodo(ab.inodo)?;
        if inodo.tipo != Tipo::Archivo {
            return Err(error_invalido("Descriptor no corresponde a archivo"));
        }

        let mut offset = ab.offset;
        if offset >= inodo.tam || buf.is_empty() {
            return Ok(0);
        }

        let por_leer = ((inodo.tam - offset) as usize).min(buf.len());
        let mut leidos = 0usize;
        let mut bloque_buf = [0u8; BLOQUE];

        while leidos < por_leer {
            let idx_logico = (offset as usize / BLOQUE) as u32;
            let off_en_bloque = offset as usize % BLOQUE;
            let trozo = (BLOQUE - off_en_bloque).min(por_leer - leidos);

            match self.obtener_bloque_logico(&inodo, idx_logico)? {
                Some(b_fis) => {
                    self.leer(b_fis, &mut bloque_buf)?;
                    buf[leidos..leidos + trozo]
                        .copy_from_slice(&bloque_buf[off_en_bloque..off_en_bloque + trozo]);
                }
                None => {
                    buf[leidos..leidos + trozo].fill(0);
                }
            }

            leidos += trozo;
            offset += trozo as u64;
        }

        self.tabla_fd[fd].as_mut().unwrap().offset = offset;
        Ok(leidos)
    }

    pub fn write(&mut self, fd: usize, datos: &[u8]) -> io::Result<usize> {
        let ab = self.obtener_fd(fd)?;
        let fin = ab
            .offset
            .checked_add(datos.len() as u64)
            .ok_or_else(|| error_invalido("Desbordamiento de tamano"))?;
        if fin > MAX_TAM_ARCHIVO as u64 {
            return Err(error_invalido("Escritura excede el tamano maximo"));
        }

        let mut inodo = self.leer_inodo(ab.inodo)?;
        if inodo.tipo != Tipo::Archivo {
            return Err(error_invalido("Descriptor no corresponde a archivo"));
        }

        let mut offset = ab.offset;
        let mut escritos = 0usize;
        let mut bloque_buf = [0u8; BLOQUE];

        while escritos < datos.len() {
            let idx_logico = (offset as usize / BLOQUE) as u32;
            let off_en_bloque = offset as usize % BLOQUE;
            let trozo = (BLOQUE - off_en_bloque).min(datos.len() - escritos);

            let b_fis = match self.asegurar_bloque_logico(&mut inodo, idx_logico) {
                Ok(b) => b,
                Err(e) => {
                    if escritos > 0 {
                        inodo.tam = inodo.tam.max(offset);
                        self.tabla_fd[fd].as_mut().unwrap().offset = offset;
                    }
                    let _ = self.escribir_inodo(ab.inodo, &inodo);
                    return Err(e);
                }
            };

            if off_en_bloque == 0 && trozo == BLOQUE {
                bloque_buf.copy_from_slice(&datos[escritos..escritos + BLOQUE]);
                self.escribir(b_fis, &bloque_buf)?;
            } else {
                self.leer(b_fis, &mut bloque_buf)?;
                bloque_buf[off_en_bloque..off_en_bloque + trozo]
                    .copy_from_slice(&datos[escritos..escritos + trozo]);
                self.escribir(b_fis, &bloque_buf)?;
            }

            escritos += trozo;
            offset += trozo as u64;
        }

        inodo.tam = inodo.tam.max(offset);
        self.escribir_inodo(ab.inodo, &inodo)?;
        self.tabla_fd[fd].as_mut().unwrap().offset = offset;
        Ok(escritos)
    }

    // Sobrescribe un archivo liberando sus bloques previos
    pub fn escribir_archivo(&mut self, n_inodo: u32, datos: &[u8]) -> io::Result<()> {
        if datos.len() > MAX_TAM_ARCHIVO {
            return Err(error_invalido("Los datos exceden el tamano maximo"));
        }

        let mut inodo = self.leer_inodo(n_inodo)?;
        if inodo.tipo != Tipo::Archivo {
            return Err(error_invalido("El inodo no es un archivo"));
        }

        self.liberar_todos_bloques_inodo(&mut inodo)?;
        self.escribir_inodo(n_inodo, &inodo)?;

        let mut escritos = 0usize;
        let mut bloque_buf = [0u8; BLOQUE];

        while escritos < datos.len() {
            let idx_logico = (escritos / BLOQUE) as u32;
            let trozo = BLOQUE.min(datos.len() - escritos);

            let b_fis = match self.asegurar_bloque_logico(&mut inodo, idx_logico) {
                Ok(b) => b,
                Err(e) => {
                    inodo.tam = escritos as u64;
                    let _ = self.escribir_inodo(n_inodo, &inodo);
                    return Err(e);
                }
            };

            bloque_buf.fill(0);
            bloque_buf[0..trozo].copy_from_slice(&datos[escritos..escritos + trozo]);
            self.escribir(b_fis, &bloque_buf)?;
            escritos += trozo;
        }

        inodo.tam = datos.len() as u64;
        self.escribir_inodo(n_inodo, &inodo)
    }

    pub fn leer_archivo(&mut self, n_inodo: u32) -> io::Result<Vec<u8>> {
        let inodo = self.leer_inodo(n_inodo)?;
        if inodo.tipo != Tipo::Archivo {
            return Err(error_invalido("El inodo no es un archivo"));
        }
        if inodo.tam == 0 {
            return Ok(Vec::new());
        }

        let total = inodo.tam as usize;
        let mut salida = vec![0u8; total];
        let mut leidos = 0usize;
        let mut bloque_buf = [0u8; BLOQUE];

        while leidos < total {
            let idx_logico = (leidos / BLOQUE) as u32;
            let trozo = BLOQUE.min(total - leidos);
            if let Some(b_fis) = self.obtener_bloque_logico(&inodo, idx_logico)? {
                self.leer(b_fis, &mut bloque_buf)?;
                salida[leidos..leidos + trozo].copy_from_slice(&bloque_buf[..trozo]);
            }
            leidos += trozo;
        }
        Ok(salida)
    }

    pub fn ls(&mut self, ruta: &str) -> io::Result<Vec<(String, u32)>> {
        let dir_inodo = self.resolver_ruta(ruta)?;
        self.listar_dir_inodo(dir_inodo)
    }

    pub fn stat(&mut self, ruta: &str) -> io::Result<StatInfo> {
        let n_inodo = self.resolver_ruta(ruta)?;
        let inodo = self.leer_inodo(n_inodo)?;
        let (bloques_datos, bloques_indirectos) = self.contar_bloques_inodo(&inodo)?;
        let capacidad_datos = bloques_datos as u64 * BLOQUE as u64;
        let fragmentacion_interna = capacidad_datos.saturating_sub(inodo.tam);

        Ok(StatInfo {
            inodo: n_inodo,
            tipo: inodo.tipo,
            enlaces: inodo.enlaces,
            tam: inodo.tam,
            bloques_datos,
            bloques_indirectos,
            bloques_totales: bloques_datos + bloques_indirectos,
            fragmentacion_interna,
        })
    }

    // Bitacora de borrado
    pub fn registrar_bitacora(
        &mut self,
        estado: u8,
        dir_padre: u32,
        n_inodo: u32,
        nombre: &str,
    ) -> io::Result<()> {
        let mut buf = [0u8; BLOQUE];
        buf[0] = estado;
        buf[1..5].copy_from_slice(&dir_padre.to_le_bytes());
        buf[5..9].copy_from_slice(&n_inodo.to_le_bytes());

        let bytes = nombre.as_bytes();
        let largo = bytes.len().min(MAX_NOMBRE);
        buf[9..9 + largo].copy_from_slice(&bytes[..largo]);

        self.escribir(BLOQUE_BITACORA, &buf)
    }

    pub fn recuperar_bitacora(&mut self) -> io::Result<()> {
        let mut buf = [0u8; BLOQUE];
        self.leer(BLOQUE_BITACORA, &mut buf)?;
        if buf[0] == 0 {
            return Ok(());
        }

        let dir_padre = u32::from_le_bytes(buf[1..5].try_into().unwrap());
        let n_inodo = u32::from_le_bytes(buf[5..9].try_into().unwrap());
        let nombre = std::str::from_utf8(&buf[9..9 + MAX_NOMBRE])
            .unwrap_or("")
            .trim_end_matches('\0')
            .to_string();

        println!(
            "Bitacora: recuperando borrado pendiente de '{}' (inodo {})",
            nombre, n_inodo
        );

        if !nombre.is_empty() {
            let _ = self.quitar_de_dir(dir_padre, &nombre);
        }
        if n_inodo < self.sb.n_inodos {
            let mut inodo = self.leer_inodo(n_inodo)?;
            self.liberar_todos_bloques_inodo(&mut inodo)?;
            self.escribir_inodo(n_inodo, &Inodo::default())?;
            self.liberar_inodo_bitmap(n_inodo)?;
        }

        self.registrar_bitacora(0, 0, 0, "")
    }

    // Cuotas de usuario
    pub fn configurar_cuota(&mut self, cuota: CuotaUsuario) {
        for c in &mut self.cuotas {
            if c.uid == cuota.uid {
                *c = cuota;
                return;
            }
        }
        self.cuotas.push(cuota);
    }

    pub fn iniciar_sesion(&mut self, uid: u32) -> io::Result<()> {
        for c in &mut self.cuotas {
            if c.uid == uid {
                let excede = c.bloques_usados > c.suave_bloques || c.inodos_usados > c.suave_inodos;
                if excede {
                    if c.advertencias == 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "Acceso denegado: sin advertencias por exceso de cuota suave",
                        ));
                    }
                    c.advertencias -= 1;
                    println!(
                        "Advertencia UID {}: limite suave excedido (bloques {}/{}, archivos {}/{}). Restantes: {}",
                        uid, c.bloques_usados, c.suave_bloques, c.inodos_usados, c.suave_inodos, c.advertencias
                    );
                }
                break;
            }
        }
        self.uid_actual = uid;
        Ok(())
    }

    fn verificar_y_sumar_inodo(&mut self) -> io::Result<()> {
        let uid = self.uid_actual;
        for c in &mut self.cuotas {
            if c.uid == uid {
                if c.inodos_usados + 1 > c.duro_inodos {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "Limite duro de archivos alcanzado",
                    ));
                }
                c.inodos_usados += 1;
                if c.inodos_usados > c.suave_inodos {
                    println!(
                        "Aviso UID {}: supero limite suave de archivos ({}/{})",
                        uid, c.inodos_usados, c.suave_inodos
                    );
                }
                break;
            }
        }
        Ok(())
    }

    fn verificar_y_sumar_bloque(&mut self) -> io::Result<()> {
        let uid = self.uid_actual;
        for c in &mut self.cuotas {
            if c.uid == uid {
                if c.bloques_usados + 1 > c.duro_bloques {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "Limite duro de bloques alcanzado",
                    ));
                }
                c.bloques_usados += 1;
                if c.bloques_usados > c.suave_bloques {
                    println!(
                        "Aviso UID {}: supero limite suave de bloques ({}/{})",
                        uid, c.bloques_usados, c.suave_bloques
                    );
                }
                break;
            }
        }
        Ok(())
    }

    fn descontar_cuota(&mut self, bloques: u32, inodos: u32) {
        let uid = self.uid_actual;
        for c in &mut self.cuotas {
            if c.uid == uid {
                c.bloques_usados = c.bloques_usados.saturating_sub(bloques);
                c.inodos_usados = c.inodos_usados.saturating_sub(inodos);
                break;
            }
        }
    }
}

// Funciones auxiliares de mapa de bits
pub fn tomar_bit(bitmap: &mut [u8], limite: u32) -> Option<u32> {
    for (i, byte) in bitmap.iter_mut().enumerate() {
        if *byte != 0xFF {
            let bit = (!*byte).trailing_zeros();
            let idx = i as u32 * 8 + bit;
            if idx >= limite {
                return None;
            }
            *byte |= 1 << bit;
            return Some(idx);
        }
    }
    None
}

pub fn marcar_bit(bitmap: &mut [u8], n: u32) {
    let byte_idx = (n as usize) / 8;
    let bit_idx = (n as usize) % 8;
    if byte_idx < bitmap.len() {
        bitmap[byte_idx] |= 1 << bit_idx;
    }
}

pub fn liberar_bit(bitmap: &mut [u8], n: u32) {
    let byte_idx = (n as usize) / 8;
    let bit_idx = (n as usize) % 8;
    if byte_idx < bitmap.len() {
        bitmap[byte_idx] &= !(1 << bit_idx);
    }
}

pub fn bit_ocupado(bitmap: &[u8], n: u32) -> bool {
    let byte_idx = (n as usize) / 8;
    let bit_idx = (n as usize) % 8;
    if byte_idx < bitmap.len() {
        (bitmap[byte_idx] & (1 << bit_idx)) != 0
    } else {
        false
    }
}
